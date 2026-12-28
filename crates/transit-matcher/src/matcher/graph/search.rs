use std::cmp::Ordering;
use std::collections::BinaryHeap;

use transit_registry::TransitMode;

use crate::config::{ModeSnapRule, RoutingConfig};
use crate::fast_hash::FastHashMap;

use super::{DENSE_EDGE_LIMIT, GraphEdge, NO_EDGE, TrackGraph};

#[derive(Debug, Clone, Copy)]
struct HeapEntry {
    cost: f32,
    edge_index: u32,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.edge_index == other.edge_index && self.cost.to_bits() == other.cost.to_bits()
    }
}

impl Eq for HeapEntry {}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.edge_index.cmp(&self.edge_index))
    }
}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

enum EdgeStateTable {
    Dense {
        generation: u32,
        seen: Vec<u32>,
        distance: Vec<f32>,
        parent: Vec<u32>,
    },
    Sparse(FastHashMap<u32, (f32, u32)>),
}

impl EdgeStateTable {
    fn new() -> Self {
        Self::Sparse(FastHashMap::default())
    }

    fn prepare(&mut self, edge_count: usize) {
        if edge_count <= DENSE_EDGE_LIMIT {
            match self {
                Self::Dense {
                    generation,
                    seen,
                    distance,
                    parent,
                } => {
                    if seen.len() < edge_count {
                        seen.resize(edge_count, 0);
                        distance.resize(edge_count, f32::INFINITY);
                        parent.resize(edge_count, NO_EDGE);
                    }
                    *generation = generation.wrapping_add(1);
                    if *generation == 0 {
                        seen.fill(0);
                        *generation = 1;
                    }
                }
                Self::Sparse(_) => {
                    *self = Self::Dense {
                        generation: 1,
                        seen: vec![0; edge_count],
                        distance: vec![f32::INFINITY; edge_count],
                        parent: vec![NO_EDGE; edge_count],
                    };
                }
            }
        } else {
            match self {
                Self::Sparse(map) => map.clear(),
                Self::Dense { .. } => *self = Self::Sparse(FastHashMap::default()),
            }
        }
    }

    #[inline]
    fn get_distance(&self, edge_index: u32) -> f32 {
        match self {
            Self::Dense {
                generation,
                seen,
                distance,
                ..
            } => {
                if seen[edge_index as usize] == *generation {
                    distance[edge_index as usize]
                } else {
                    f32::INFINITY
                }
            }
            Self::Sparse(map) => map
                .get(&edge_index)
                .map_or(f32::INFINITY, |&(value, _)| value),
        }
    }

    #[inline]
    fn get_parent(&self, edge_index: u32) -> u32 {
        match self {
            Self::Dense {
                generation,
                seen,
                parent,
                ..
            } => {
                if seen[edge_index as usize] == *generation {
                    parent[edge_index as usize]
                } else {
                    NO_EDGE
                }
            }
            Self::Sparse(map) => map.get(&edge_index).map_or(NO_EDGE, |&(_, parent)| parent),
        }
    }

    #[inline]
    fn set(&mut self, edge_index: u32, cost: f32, previous_edge: u32) {
        match self {
            Self::Dense {
                generation,
                seen,
                distance,
                parent,
            } => {
                let slot = edge_index as usize;
                seen[slot] = *generation;
                distance[slot] = cost;
                parent[slot] = previous_edge;
            }
            Self::Sparse(map) => {
                map.insert(edge_index, (cost, previous_edge));
            }
        }
    }
}

/// Reusable thread-local Dijkstra workspace with generation counters and edge-based turn state.
pub struct SearchWorkspace {
    state: EdgeStateTable,
    heap: BinaryHeap<HeapEntry>,
    target_best: Vec<(f32, u32)>,
}

impl Default for SearchWorkspace {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchWorkspace {
    pub fn new() -> Self {
        Self {
            state: EdgeStateTable::new(),
            heap: BinaryHeap::with_capacity(256),
            target_best: Vec::with_capacity(16),
        }
    }

    #[inline]
    fn turn_penalty(
        incoming_edge: GraphEdge,
        outgoing_edge: GraphEdge,
        mode: TransitMode,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> Option<f32> {
        if rule.forbid_uturns && outgoing_edge.to == incoming_edge.from {
            return None;
        }
        let cos_turn =
            incoming_edge.dir_ux * outgoing_edge.dir_ux + incoming_edge.dir_uy * outgoing_edge.dir_uy;
        if mode.is_rail_like() {
            if cos_turn < routing.rail_sharp_turn_cos as f32 {
                return None;
            }
            Some(0.0)
        } else if cos_turn < routing.road_sharp_turn_cos as f32 {
            Some(routing.road_sharp_turn_penalty_m as f32)
        } else {
            Some(0.0)
        }
    }

    /// Single-source multi-target edge-based Dijkstra search.
    ///
    /// Returns a slice of `(distance_m, final_edge_index)` aligned 1-to-1 with `targets`
    /// (`distance_m == f32::INFINITY` if unreachable within `max_budget_m`).
    #[allow(clippy::too_many_arguments)]
    pub fn multi_target_dijkstra(
        &mut self,
        graph: &TrackGraph,
        source_node: u32,
        incoming_edge: Option<u32>,
        targets: &[u32],
        max_budget_m: f32,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> &[(f32, u32)] {
        self.target_best.clear();
        self.target_best
            .resize(targets.len(), (f32::INFINITY, NO_EDGE));

        let mut remaining_targets = 0usize;
        for (index, &target) in targets.iter().enumerate() {
            if target == source_node {
                self.target_best[index] = (0.0, incoming_edge.unwrap_or(NO_EDGE));
            } else {
                remaining_targets += 1;
            }
        }
        if remaining_targets == 0 || graph.edges.is_empty() {
            return &self.target_best;
        }

        self.state.prepare(graph.edges.len());
        self.heap.clear();

        let incoming_edge_data = incoming_edge
            .filter(|&edge_index| edge_index != NO_EDGE && (edge_index as usize) < graph.edges.len())
            .map(|edge_index| graph.edges[edge_index as usize]);

        for edge_index in graph.outgoing_range(source_node) {
            let edge = graph.edges[edge_index];
            let penalty = if let Some(in_edge) = incoming_edge_data {
                let Some(turn_cost) = Self::turn_penalty(in_edge, edge, graph.mode, rule, routing)
                else {
                    continue;
                };
                turn_cost
            } else {
                0.0
            };
            let cost = edge.cost_m + penalty;
            if cost <= max_budget_m {
                self.state.set(edge_index as u32, cost, NO_EDGE);
                self.heap.push(HeapEntry {
                    cost,
                    edge_index: edge_index as u32,
                });
            }
        }

        while let Some(HeapEntry { cost, edge_index }) = self.heap.pop() {
            if cost > max_budget_m || cost > self.state.get_distance(edge_index) {
                continue;
            }
            let current_edge = graph.edges[edge_index as usize];
            let current_node = current_edge.to;

            for (index, &target) in targets.iter().enumerate() {
                if target == current_node && cost < self.target_best[index].0 {
                    if self.target_best[index].0.is_infinite() {
                        remaining_targets -= 1;
                    }
                    self.target_best[index] = (cost, edge_index);
                }
            }
            if remaining_targets == 0 {
                break;
            }

            for next_index in graph.outgoing_range(current_node) {
                let next_edge = graph.edges[next_index];
                let Some(penalty) =
                    Self::turn_penalty(current_edge, next_edge, graph.mode, rule, routing)
                else {
                    continue;
                };
                let next_cost = cost + next_edge.cost_m + penalty;
                if next_cost <= max_budget_m
                    && next_cost < self.state.get_distance(next_index as u32)
                {
                    self.state.set(next_index as u32, next_cost, edge_index);
                    self.heap.push(HeapEntry {
                        cost: next_cost,
                        edge_index: next_index as u32,
                    });
                }
            }
        }

        &self.target_best
    }

    /// Reconstructs the shortest node sequence `source_node -> ... -> destination_node` and final incoming edge.
    #[allow(clippy::too_many_arguments)]
    pub fn shortest_path_nodes(
        &mut self,
        graph: &TrackGraph,
        source_node: u32,
        incoming_edge: Option<u32>,
        destination_node: u32,
        max_budget_m: f32,
        rule: &ModeSnapRule,
        routing: &RoutingConfig,
    ) -> Option<(Vec<u32>, Option<u32>)> {
        if source_node == destination_node {
            return Some((vec![source_node], incoming_edge));
        }
        let target = [destination_node];
        let results = self.multi_target_dijkstra(
            graph,
            source_node,
            incoming_edge,
            &target,
            max_budget_m,
            rule,
            routing,
        );
        let (distance, end_edge) = results[0];
        if !distance.is_finite() || end_edge == NO_EDGE {
            return None;
        }
        let mut nodes = Vec::new();
        let mut current = end_edge;
        let mut guard = 0usize;
        while current != NO_EDGE && guard < graph.edges.len() + 1 {
            guard += 1;
            let edge = graph.edges[current as usize];
            nodes.push(edge.to);
            let previous = self.state.get_parent(current);
            if previous == NO_EDGE {
                nodes.push(edge.from);
                break;
            }
            current = previous;
        }
        nodes.reverse();
        Some((nodes, Some(end_edge)))
    }
}
