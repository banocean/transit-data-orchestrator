use std::collections::HashMap;
use std::num::NonZeroU16;

use serde::{Deserialize, Serialize};

use crate::string_pool::{StrId, StringPool, StringPoolBuilder};
use crate::{CanonicalStopId, Csr, FeedId, RouteId, TransitMode};

/// Lightweight, dependency-free Gregorian calendar date (`YYYY-MM-DD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct CalendarDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CalendarDate {
    #[inline]
    pub fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
    }

    #[inline]
    pub fn days_in_month(year: i32, month: u8) -> u8 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if Self::is_leap_year(year) {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }

    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        let max_day = Self::days_in_month(year, month);
        if max_day == 0 || day == 0 || day > max_day {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn from_yyyymmdd(ymd: u32) -> Option<Self> {
        let year = (ymd / 10_000) as i32;
        let month = ((ymd / 100) % 100) as u8;
        let day = (ymd % 100) as u8;
        Self::new(year, month, day)
    }

    #[inline]
    pub fn to_yyyymmdd(self) -> u32 {
        (self.year as u32) * 10_000 + (self.month as u32) * 100 + (self.day as u32)
    }

    /// Days since Unix epoch `1970-01-01` (Howard Hinnant's civil-to-days algorithm).
    #[inline]
    pub fn days_since_epoch(self) -> i64 {
        let y = i64::from(self.year) - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = i64::from(self.month);
        let d = i64::from(self.day);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// Constructs a `CalendarDate` from days since Unix epoch `1970-01-01`.
    #[inline]
    pub fn from_days_since_epoch(days: i64) -> Self {
        let z = days + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = mp + if mp < 10 { 3 } else { -9 };
        let year = y + if m <= 2 { 1 } else { 0 };
        Self {
            year: year as i32,
            month: m as u8,
            day: d as u8,
        }
    }

    /// Weekday index where `0 = Monday .. 6 = Sunday`.
    #[inline]
    pub fn weekday_from_monday(self) -> u8 {
        // 1970-01-01 was Thursday (index 3 from Monday).
        (self.days_since_epoch() + 3).rem_euclid(7) as u8
    }

    #[inline]
    pub fn prev_day(self) -> Self {
        Self::from_days_since_epoch(self.days_since_epoch() - 1)
    }
}

/// Compact representation of GTFS `calendar.txt` + `calendar_dates.txt` for a single `service_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct ServiceCalendar {
    pub service_id: u32,
    /// Bitmask of active weekdays: bit 0 = Mon .. bit 6 = Sun.
    pub weekday_mask: u8,
    /// Inclusive `YYYYMMDD` range (`0` if defined purely by `added_dates`).
    pub start_date: u32,
    pub end_date: u32,
    /// Sorted `YYYYMMDD` exception additions (`exception_type = 1`).
    pub added_dates: Vec<u32>,
    /// Sorted `YYYYMMDD` exception removals (`exception_type = 2`).
    pub removed_dates: Vec<u32>,
}

impl ServiceCalendar {
    pub fn is_active_on(&self, date: CalendarDate) -> bool {
        let ymd = date.to_yyyymmdd();
        if self.removed_dates.binary_search(&ymd).is_ok() {
            return false;
        }
        if self.added_dates.binary_search(&ymd).is_ok() {
            return true;
        }
        self.start_date > 0
            && ymd >= self.start_date
            && ymd <= self.end_date
            && (self.weekday_mask & (1u8 << date.weekday_from_monday())) != 0
    }
}

/// A single scheduled departure from a canonical stop (time stored as seconds since service-day midnight,
/// supporting GTFS `>= 24:00:00` overnight trips like `25:15:00` = `90900`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Departure {
    pub feed_id: FeedId,
    pub service_id: u32,
    pub trip_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_id: Option<RouteId>,
    pub route_short_name: String,
    pub headsign: String,
    pub mode: TransitMode,
    pub departure_sec: u32,
    pub arrival_sec: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform_code: Option<String>,
}

/// Deduplicated trip-level metadata shared across all stop departures of the same trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct TripMeta {
    feed_id: FeedId,
    service_id: u32,
    trip_id: StrId,
    route_id: Option<RouteId>,
    route_short_name: StrId,
    headsign: StrId,
    mode: TransitMode,
}

/// Compact 12-byte `Copy` departure entry stored in CSR order per stop (zero heap strings).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct CompactDeparture {
    trip_idx: u32,
    departure_sec: u32,
    dwell_sec: u16,
    platform_code: Option<NonZeroU16>,
}

/// Finalized, CSR-indexed departure timetable per `CanonicalStopId` + `ServiceCalendar` table.
/// Handles both same-day services and yesterday's `>= 24:00:00` overnight trips seamlessly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct ScheduleStore {
    calendars: Box<[ServiceCalendar]>,
    strings: StringPool,
    platform_codes: StringPool,
    trips: Box<[TripMeta]>,
    departures_by_stop: Csr<CompactDeparture>,
}

impl ScheduleStore {
    pub fn empty(stop_count: usize) -> Self {
        Self {
            calendars: Box::new([]),
            strings: StringPool::empty(),
            platform_codes: StringPool::empty(),
            trips: Box::new([]),
            departures_by_stop: Csr::from_vecs(vec![Vec::new(); stop_count]),
        }
    }

    pub fn from_grouped(calendars: Vec<ServiceCalendar>, groups: Vec<Vec<Departure>>) -> Self {
        let mut strings = StringPoolBuilder::new();
        let mut platform_codes = StringPoolBuilder::new();
        let mut trips: Vec<TripMeta> = Vec::new();
        let mut trip_dedup: HashMap<TripMeta, u32> = HashMap::new();

        let mut compact_groups: Vec<Vec<CompactDeparture>> = Vec::with_capacity(groups.len());
        for group in groups {
            let mut cg: Vec<CompactDeparture> = Vec::with_capacity(group.len());
            for d in group {
                let meta = TripMeta {
                    feed_id: d.feed_id,
                    service_id: d.service_id,
                    trip_id: strings.intern(&d.trip_id),
                    route_id: d.route_id,
                    route_short_name: strings.intern(&d.route_short_name),
                    headsign: strings.intern(&d.headsign),
                    mode: d.mode,
                };
                let trip_idx = *trip_dedup.entry(meta).or_insert_with(|| {
                    let idx = trips.len() as u32;
                    trips.push(meta);
                    idx
                });

                let platform_code = d
                    .platform_code
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .and_then(|pc| NonZeroU16::new((platform_codes.intern(pc).0 + 1).min(u16::MAX as u32) as u16));
                let dwell_sec = d.departure_sec.saturating_sub(d.arrival_sec).min(u16::MAX as u32) as u16;
                cg.push(CompactDeparture {
                    trip_idx,
                    departure_sec: d.departure_sec,
                    dwell_sec,
                    platform_code,
                });
            }
            cg.sort_unstable_by_key(|d| d.departure_sec);
            compact_groups.push(cg);
        }

        Self {
            calendars: calendars.into_boxed_slice(),
            strings: strings.finalize(),
            platform_codes: platform_codes.finalize(),
            trips: trips.into_boxed_slice(),
            departures_by_stop: Csr::from_vecs(compact_groups),
        }
    }

    fn materialize(&self, cd: CompactDeparture, sub_day: bool) -> Departure {
        let t = self.trips[cd.trip_idx as usize];
        let departure_sec = if sub_day {
            cd.departure_sec.saturating_sub(86_400)
        } else {
            cd.departure_sec
        };
        Departure {
            feed_id: t.feed_id,
            service_id: t.service_id,
            trip_id: self.strings.get(t.trip_id).to_string(),
            route_id: t.route_id,
            route_short_name: self.strings.get(t.route_short_name).to_string(),
            headsign: self.strings.get(t.headsign).to_string(),
            mode: t.mode,
            departure_sec,
            arrival_sec: departure_sec.saturating_sub(cd.dwell_sec as u32),
            platform_code: cd
                .platform_code
                .map(|id| self.platform_codes.get(StrId((id.get() - 1) as u32)).to_string()),
        }
    }

    #[inline]
    pub fn calendar_count(&self) -> usize {
        self.calendars.len()
    }

    #[inline]
    pub fn departure_count(&self) -> usize {
        self.departures_by_stop.total_values()
    }

    /// Returns `(min_yyyymmdd, max_yyyymmdd)` across all loaded service calendars, if any.
    pub fn date_range(&self) -> Option<(u32, u32)> {
        let mut min_d = u32::MAX;
        let mut max_d = 0u32;
        for c in self.calendars.iter() {
            if c.start_date > 0 {
                min_d = min_d.min(c.start_date);
                max_d = max_d.max(c.end_date);
            }
            if let Some(&first) = c.added_dates.first() {
                min_d = min_d.min(first);
            }
            if let Some(&last) = c.added_dates.last() {
                max_d = max_d.max(last);
            }
        }
        if min_d <= max_d && max_d > 0 {
            Some((min_d, max_d))
        } else {
            None
        }
    }

    fn service_active(&self, service_id: u32, date: CalendarDate) -> bool {
        // If no calendars were loaded (e.g. simple test store), treat all services as active
        if self.calendars.is_empty() {
            return true;
        }
        self.calendars
            .get(service_id as usize)
            .is_some_and(|c| c.is_active_on(date))
    }

    /// Returns up to `limit` departures at `stop_id` on `date` within `[from_sec, from_sec + window_sec]`,
    /// automatically including active overnight (`>= 24:00`) trips from `date - 1 day`.
    pub fn query_departures(
        &self,
        stop_id: CanonicalStopId,
        date: CalendarDate,
        from_sec: u32,
        window_sec: u32,
        limit: usize,
    ) -> Vec<Departure> {
        let slice = self.departures_by_stop.get(stop_id.0 as usize);
        if slice.is_empty() || limit == 0 {
            return Vec::new();
        }
        let end_sec = from_sec.saturating_add(window_sec);
        let mut results: Vec<Departure> = Vec::new();

        // 1. Yesterday's active overnight trips (`>= 86400s`, e.g. `24:25:00` = `00:25` today)
        let prev_date = date.prev_day();
        let y_from = from_sec.saturating_add(86_400);
        let y_end = end_sec.saturating_add(86_400);
        let start = slice.partition_point(|d| d.departure_sec < y_from);
        for &d in &slice[start..] {
            if d.departure_sec > y_end {
                break;
            }
            let service_id = self.trips[d.trip_idx as usize].service_id;
            if self.service_active(service_id, prev_date) {
                results.push(self.materialize(d, true));
                if results.len() >= limit {
                    break;
                }
            }
        }

        // 2. Today's active services in `[from_sec, end_sec]`
        let start = slice.partition_point(|d| d.departure_sec < from_sec);
        for &d in &slice[start..] {
            if d.departure_sec > end_sec {
                break;
            }
            let service_id = self.trips[d.trip_idx as usize].service_id;
            if self.service_active(service_id, date) {
                results.push(self.materialize(d, false));
                if results.len() >= limit * 2 {
                    break;
                }
            }
        }

        results.sort_unstable_by_key(|d| d.departure_sec);
        results.truncate(limit);
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_date_weekday_and_leap_year() {
        // 1970-01-01 was Thursday (3 from Monday)
        let epoch = CalendarDate::new(1970, 1, 1).unwrap();
        assert_eq!(epoch.days_since_epoch(), 0);
        assert_eq!(epoch.weekday_from_monday(), 3);
        assert_eq!(epoch.prev_day(), CalendarDate::new(1969, 12, 31).unwrap());

        // 2024 was a leap year: day before Mar 1 is Feb 29
        let mar1_2024 = CalendarDate::new(2024, 3, 1).unwrap();
        assert_eq!(mar1_2024.prev_day(), CalendarDate::new(2024, 2, 29).unwrap());
        assert_eq!(mar1_2024.weekday_from_monday(), 4); // Friday

        // 2026-12-17 is Thursday (3 from Monday)
        let d = CalendarDate::new(2026, 12, 17).unwrap();
        assert_eq!(d.to_yyyymmdd(), 20261217);
        assert_eq!(CalendarDate::from_yyyymmdd(20261217), Some(d));
        assert_eq!(d.weekday_from_monday(), 3);
    }
}
