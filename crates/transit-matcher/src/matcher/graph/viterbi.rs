use transit_registry::{TransitMode, WayDir};

use crate::config::{MatchConfig, ModeSnapRule, RoutingConfig};
use crate::fast_hash::FastHashMap;
use crate::geo::{
    distance_meters, project_point_to_segment_xy, subsample_shape, unit_vector_xy,
};

use super::search::SearchWorkspace;
use super::{NO_EDGE, TrackGraph};

#[derive(Debug, Clone, Copy)]
struct SampleCandidate {
    node: u32,
    emission_m: f64,
}

/// Result of map-matching a GTFS polyline against a [`TrackGraph`].
///
/// Routing gaps split into distinct contiguous chains without synthetic teleport edges.
#[derive(Debug, Clone, Default)]
pub struct MatchedShape {
    pub chains: Vec<Vec<u32>>,
    pub snap_failures: usize,
    pub route_gaps: usize,
}

fn gather_candidates(
    graph: &TrackGraph,
    sample_wgs84: [f64; 2],
    sample_xy: [f64; 2],
    heading_xy: Option<[f64; 2]>,
    rule: &ModeSnapRule,
    routing: &RoutingConfig,
) -> Vec<SampleCandidate> {
    let max_snap = rule.max_path_snap_m;
    let search_snap = max_snap * graph.projection.search_radius_factor(sample_wgs84[1]);
    let max_squared = search_snap * search_snap;
    let mut best_by_node: FastHashMap<u32, f64> = FastHashMap::default();

    for (item, distance_squared) in graph
        .edge_rtree
        .nearest_neighbor_iter_with_distance_2(&sample_xy)
        .take(routing.rtree_candidate_scan_limit)
    {
        if distance_squared > max_squared {
            break;
        }
        let (projected_xy, _) = project_point_to_segment_xy(sample_xy, item.from_xy, item.to_xy);
        let projected_distance =
            distance_meters(sample_wgs84, graph.projection.unproject(projected_xy));
        if projected_distance > max_snap {
            continue;
        }

        let mut penalty = projected_distance;
        let edge_unit = unit_vector_xy(item.from_xy, item.to_xy);
        if let (Some(heading), Some(edge_dir)) = (heading_xy, edge_unit) {
            let dot = heading[0] * edge_dir[0] + heading[1] * edge_dir[1];
            if rule.respect_oneway {
                match item.dir {
                    WayDir::Forward if dot < -0.25 => penalty += routing.wrong_way_penalty_m,
                    WayDir::Backward if dot > 0.25 => penalty += routing.wrong_way_penalty_m,
                    WayDir::PreferForward if dot < -0.25 => {
                        penalty += routing.prefer_wrong_way_penalty_m;
                    }
                    WayDir::PreferBackward if dot > 0.25 => {
                        penalty += routing.prefer_wrong_way_penalty_m;
                    }
                    _ => {}
                }
            }
            penalty = (penalty - routing.heading_alignment_bonus_m * dot.abs()).max(0.0);
        }

        let dist_from_sq =
            (sample_xy[0] - item.from_xy[0]).powi(2) + (sample_xy[1] - item.from_xy[1]).powi(2);
        let dist_to_sq =
            (sample_xy[0] - item.to_xy[0]).powi(2) + (sample_xy[1] - item.to_xy[1]).powi(2);
        let (closer, farther) = if dist_from_sq <= dist_to_sq {
            (item.from, item.to)
        } else {
            (item.to, item.from)
        };

        for (node, candidate_penalty) in [(closer, penalty), (farther, penalty + 1.0)] {
            best_by_node
                .entry(node)
                .and_modify(|current| {
                    if candidate_penalty < *current {
                        *current = candidate_penalty;
                    }
                })
                .or_insert(candidate_penalty);
        }
    }

    let mut candidates: Vec<SampleCandidate> = best_by_node
        .into_iter()
        .map(|(node, emission_m)| SampleCandidate { node, emission_m })
        .collect();
    candidates.sort_unstable_by(|left, right| {
        left.emission_m
            .total_cmp(&right.emission_m)
            .then_with(|| left.node.cmp(&right.node))
    });
    candidates.truncate(routing.candidate_limit);
    candidates
}

fn search_budget_m(straight_distance_m: f64, routing: &RoutingConfig) -> f32 {
    (straight_distance_m * routing.path_budget_factor + routing.path_budget_base_m)
        .max(routing.path_budget_min_m) as f32
}

fn reconstruct_chain(
    graph: &TrackGraph,
    chosen_nodes: &[u32],
    sample_wgs84: &[[f64; 2]],
    rule: &ModeSnapRule,
    routing: &RoutingConfig,
    workspace: &mut SearchWorkspace,
) -> Vec<Vec<u32>> {
    if chosen_nodes.len() < 2 {
        return Vec::new();
    }
    let mut chains: Vec<Vec<u32>> = Vec::new();
    let mut current_chain: Vec<u32> = vec![chosen_nodes[0]];
    let mut incoming_edge: Option<u32> = None;

    for index in 0..chosen_nodes.len() - 1 {
        let from_node = chosen_nodes[index];
        let to_node = chosen_nodes[index + 1];
        if from_node == to_node {
            continue;
        }
        let straight = distance_meters(sample_wgs84[index], sample_wgs84[index + 1]);
        let node_distance = distance_meters(
            graph.coords_wgs84[from_node as usize],
            graph.coords_wgs84[to_node as usize],
        );
        let budget = search_budget_m(straight.max(node_distance), routing);
        if let Some((segment_nodes, end_edge)) = workspace.shortest_path_nodes(
            graph,
            from_node,
            incoming_edge,
            to_node,
            budget,
            rule,
            routing,
        ) {
            if current_chain.last() == segment_nodes.first() {
                current_chain.extend_from_slice(&segment_nodes[1..]);
            } else {
                current_chain.extend_from_slice(&segment_nodes);
            }
            incoming_edge = end_edge;
        } else {
            if current_chain.len() >= 2 {
                chains.push(std::mem::take(&mut current_chain));
            } else {
                current_chain.clear();
            }
            current_chain.push(to_node);
            incoming_edge = None;
        }
    }
    if current_chain.len() >= 2 {
        chains.push(current_chain);
    }
    chains
}

type ValidStep = ([f64; 2], [f64; 2], Vec<SampleCandidate>);

#[allow(clippy::too_many_arguments)]
fn flush_viterbi_segment(
    graph: &TrackGraph,
    rule: &ModeSnapRule,
    routing: &RoutingConfig,
    start_index: usize,
    end_index: usize,
    final_costs: &[f64],
    backpointers: &[Vec<usize>],
    steps: &[ValidStep],
    workspace: &mut SearchWorkspace,
    output_chains: &mut Vec<Vec<u32>>,
) {
    if end_index <= start_index {
        return;
    }
    let Some((mut best_index, _)) = final_costs
        .iter()
        .enumerate()
        .filter(|(_, cost)| cost.is_finite())
        .min_by(|left, right| left.1.total_cmp(right.1))
    else {
        return;
    };
    let length = end_index - start_index + 1;
    let mut chosen_nodes = vec![0u32; length];
    let mut chosen_wgs84 = vec![[0.0; 2]; length];
    chosen_nodes[length - 1] = steps[end_index].2[best_index].node;
    chosen_wgs84[length - 1] = steps[end_index].0;
    for step_offset in (0..backpointers.len()).rev() {
        best_index = backpointers[step_offset][best_index];
        let step_index = start_index + step_offset;
        chosen_nodes[step_offset] = steps[step_index].2[best_index].node;
        chosen_wgs84[step_offset] = steps[step_index].0;
    }
    let built = reconstruct_chain(graph, &chosen_nodes, &chosen_wgs84, rule, routing, workspace);
    output_chains.extend(built);
}

/// Map-matches a GTFS shape polyline onto `graph` using Viterbi HMM decoding (or greedy chaining
/// when `routing.use_viterbi_hmm == false`), splitting cleanly on routing gaps.
pub fn match_shape(
    graph: &TrackGraph,
    mode: TransitMode,
    raw_points: &[[f64; 2]],
    config: &MatchConfig,
    workspace: &mut SearchWorkspace,
) -> MatchedShape {
    let mut result = MatchedShape::default();
    if raw_points.len() < 2 || graph.edges.is_empty() {
        return result;
    }

    let rule = config.modes.get(mode);
    let routing = &config.routing;
    let samples = subsample_shape(raw_points, config.sample_step_m);
    if samples.len() < 2 {
        return result;
    }

    let sample_xys: Vec<[f64; 2]> = samples
        .iter()
        .map(|&point| graph.projection.project(point))
        .collect();

    let mut valid_steps: Vec<ValidStep> = Vec::with_capacity(samples.len());
    for index in 0..samples.len() {
        let heading = if index > 0 && index + 1 < samples.len() {
            unit_vector_xy(sample_xys[index - 1], sample_xys[index + 1])
        } else if index + 1 < samples.len() {
            unit_vector_xy(sample_xys[index], sample_xys[index + 1])
        } else {
            unit_vector_xy(sample_xys[index - 1], sample_xys[index])
        };
        let candidates = gather_candidates(
            graph,
            samples[index],
            sample_xys[index],
            heading,
            rule,
            routing,
        );
        if candidates.is_empty() {
            result.snap_failures += 1;
        } else {
            valid_steps.push((samples[index], sample_xys[index], candidates));
        }
    }

    if valid_steps.len() < 2 {
        return result;
    }

    let sigma = routing.hmm_emission_sigma_m.max(1.0);
    let beta = routing.hmm_transition_beta_m.max(1.0);
    let emission_nll = |candidate: SampleCandidate| -> f64 {
        let ratio = candidate.emission_m / sigma;
        0.5 * ratio * ratio
    };

    if !routing.use_viterbi_hmm {
        let chosen_nodes: Vec<u32> = valid_steps
            .iter()
            .map(|(_, _, candidates)| candidates[0].node)
            .collect();
        let wgs84: Vec<[f64; 2]> = valid_steps.iter().map(|(point, _, _)| *point).collect();
        let chains = reconstruct_chain(graph, &chosen_nodes, &wgs84, rule, routing, workspace);
        result.route_gaps = chains.len().saturating_sub(1);
        result.chains = chains;
        return result;
    }

    let mut segment_start = 0usize;
    let mut previous_costs: Vec<f64> = valid_steps[0]
        .2
        .iter()
        .map(|&candidate| emission_nll(candidate))
        .collect();
    let mut previous_incoming_edges: Vec<Option<u32>> = vec![None; valid_steps[0].2.len()];
    let mut backpointers: Vec<Vec<usize>> = Vec::new();
    let mut target_nodes_buffer: Vec<u32> = Vec::with_capacity(routing.candidate_limit);
    let mut active_target_indices: Vec<usize> = Vec::with_capacity(routing.candidate_limit);
    let mut active_node_dists: Vec<f64> = Vec::with_capacity(routing.candidate_limit);
    let mut curr_emissions: Vec<f64> = Vec::with_capacity(routing.candidate_limit);
    let mut prev_order: Vec<usize> = Vec::with_capacity(routing.candidate_limit);

    for step in 1..valid_steps.len() {
        let (previous_wgs84, previous_xy, ref previous_candidates) = valid_steps[step - 1];
        let (current_wgs84, current_xy, ref current_candidates) = valid_steps[step];
        let straight = distance_meters(previous_wgs84, current_wgs84);
        let step_dx = current_xy[0] - previous_xy[0];
        let step_dy = current_xy[1] - previous_xy[1];
        let step_length_xy = (step_dx * step_dx + step_dy * step_dy).sqrt();

        curr_emissions.clear();
        curr_emissions.extend(current_candidates.iter().map(|&c| emission_nll(c)));

        let mut current_costs = vec![f64::INFINITY; current_candidates.len()];
        let mut current_backpointers = vec![0usize; current_candidates.len()];
        let mut current_incoming_edges: Vec<Option<u32>> = vec![None; current_candidates.len()];

        prev_order.clear();
        prev_order.extend(
            (0..previous_candidates.len()).filter(|&i| previous_costs[i].is_finite()),
        );
        prev_order.sort_unstable_by(|&a, &b| previous_costs[a].total_cmp(&previous_costs[b]));

        for &prev_index in &prev_order {
            let previous_candidate = previous_candidates[prev_index];
            let base_cost = previous_costs[prev_index];
            let previous_node_wgs84 = graph.coords_wgs84[previous_candidate.node as usize];
            let previous_node_xy = graph.coords_xy[previous_candidate.node as usize];

            target_nodes_buffer.clear();
            active_target_indices.clear();
            active_node_dists.clear();

            let mut max_node_distance = straight;
            let mut all_active_have_bound = true;
            let mut max_useful_route_dist = 0.0_f64;

            for (curr_index, candidate) in current_candidates.iter().enumerate() {
                let min_possible = base_cost + curr_emissions[curr_index];
                if min_possible >= current_costs[curr_index] {
                    continue;
                }
                let node_dist = distance_meters(
                    previous_node_wgs84,
                    graph.coords_wgs84[candidate.node as usize],
                );
                max_node_distance = max_node_distance.max(node_dist);
                if current_costs[curr_index].is_finite() {
                    let slack = current_costs[curr_index] - min_possible;
                    let useful = node_dist + slack * beta + 1e-3;
                    max_useful_route_dist = max_useful_route_dist.max(useful);
                } else {
                    all_active_have_bound = false;
                }
                target_nodes_buffer.push(candidate.node);
                active_target_indices.push(curr_index);
                active_node_dists.push(node_dist);
            }

            if target_nodes_buffer.is_empty() {
                continue;
            }

            let mut budget = search_budget_m(max_node_distance, routing);
            if all_active_have_bound {
                budget = budget.min(max_useful_route_dist as f32);
            }

            let distances = workspace.multi_target_dijkstra(
                graph,
                previous_candidate.node,
                previous_incoming_edges[prev_index],
                &target_nodes_buffer,
                budget,
                rule,
                routing,
            );
            for (local_idx, &(route_distance, end_edge)) in distances.iter().enumerate() {
                if !route_distance.is_finite() {
                    continue;
                }
                let curr_index = active_target_indices[local_idx];
                let target_node = current_candidates[curr_index].node as usize;
                let node_distance = active_node_dists[local_idx];
                let mut backward_penalty = 0.0;
                if step_length_xy > 10.0 && node_distance > 15.0 {
                    let target_xy = graph.coords_xy[target_node];
                    let node_dx = target_xy[0] - previous_node_xy[0];
                    let node_dy = target_xy[1] - previous_node_xy[1];
                    let node_length = (node_dx * node_dx + node_dy * node_dy).sqrt();
                    if node_length > 1.0
                        && (node_dx * step_dx + node_dy * step_dy) / (node_length * step_length_xy)
                            < -0.25
                    {
                        backward_penalty = node_distance / beta;
                    }
                }
                let transition_nll =
                    ((route_distance as f64) - node_distance).abs() / beta + backward_penalty;
                let total = base_cost + transition_nll + curr_emissions[curr_index];
                if total < current_costs[curr_index] {
                    current_costs[curr_index] = total;
                    current_backpointers[curr_index] = prev_index;
                    current_incoming_edges[curr_index] = (end_edge != NO_EDGE).then_some(end_edge);
                }
            }
        }

        let any_reachable = current_costs.iter().any(|cost| cost.is_finite());
        if any_reachable {
            backpointers.push(current_backpointers);
            previous_costs = current_costs;
            previous_incoming_edges = current_incoming_edges;
        } else {
            result.route_gaps += 1;
            flush_viterbi_segment(
                graph,
                rule,
                routing,
                segment_start,
                step - 1,
                &previous_costs,
                &backpointers,
                &valid_steps,
                workspace,
                &mut result.chains,
            );
            segment_start = step;
            backpointers.clear();
            previous_costs = current_candidates
                .iter()
                .map(|&candidate| emission_nll(candidate))
                .collect();
            previous_incoming_edges = vec![None; current_candidates.len()];
        }
    }

    flush_viterbi_segment(
        graph,
        rule,
        routing,
        segment_start,
        valid_steps.len() - 1,
        &previous_costs,
        &backpointers,
        &valid_steps,
        workspace,
        &mut result.chains,
    );

    result
}
