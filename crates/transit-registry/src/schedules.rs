use std::collections::HashMap;
use std::num::NonZeroU32;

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
        if year < 0 {
            return None;
        }
        let max_day = Self::days_in_month(year, month);
        if max_day == 0 || day == 0 || day > max_day {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn from_yyyymmdd(yyyymmdd: u32) -> Option<Self> {
        let year = (yyyymmdd / 10_000) as i32;
        let month = ((yyyymmdd / 100) % 100) as u8;
        let day = (yyyymmdd % 100) as u8;
        Self::new(year, month, day)
    }

    #[inline]
    pub fn to_yyyymmdd(self) -> u32 {
        let year = u32::try_from(self.year).unwrap_or(0);
        year * 10_000 + (self.month as u32) * 100 + (self.day as u32)
    }

    /// Days since Unix epoch `1970-01-01` (Howard Hinnant's civil-to-days algorithm).
    #[inline]
    pub fn days_since_epoch(self) -> i64 {
        let adjusted_year = i64::from(self.year) - if self.month <= 2 { 1 } else { 0 };
        let era = if adjusted_year >= 0 {
            adjusted_year
        } else {
            adjusted_year - 399
        } / 400;
        let year_of_era = adjusted_year - era * 400;
        let month = i64::from(self.month);
        let day = i64::from(self.day);
        let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        era * 146_097 + day_of_era - 719_468
    }

    /// Constructs a `CalendarDate` from days since Unix epoch `1970-01-01`.
    #[inline]
    pub fn from_days_since_epoch(days: i64) -> Self {
        let shifted_days = days + 719_468;
        let era = if shifted_days >= 0 {
            shifted_days
        } else {
            shifted_days - 146_096
        } / 146_097;
        let day_of_era = shifted_days - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146_096) / 365;
        let year_base = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
        let month = month_prime + if month_prime < 10 { 3 } else { -9 };
        let year = year_base + if month <= 2 { 1 } else { 0 };
        Self {
            year: year as i32,
            month: month as u8,
            day: day as u8,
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
        let yyyymmdd = date.to_yyyymmdd();
        if self.removed_dates.binary_search(&yyyymmdd).is_ok() {
            return false;
        }
        if self.added_dates.binary_search(&yyyymmdd).is_ok() {
            return true;
        }
        self.start_date > 0
            && yyyymmdd >= self.start_date
            && yyyymmdd <= self.end_date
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

/// Compact 16-byte `Copy` departure entry stored in CSR order per stop (zero heap strings).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct CompactDeparture {
    trip_index: u32,
    departure_sec: u32,
    platform_code: Option<NonZeroU32>,
    dwell_sec: u16,
}

/// Streaming builder for [`ScheduleStore`] that interns trip metadata and writes
/// compact 16-byte `Copy` departures directly, avoiding intermediate heap-allocated [`Departure`]s.
pub struct ScheduleStoreBuilder {
    pub calendars: Vec<ServiceCalendar>,
    strings: StringPoolBuilder,
    platform_codes: StringPoolBuilder,
    trips: Vec<TripMeta>,
    trip_dedup: HashMap<TripMeta, u32>,
    groups: Vec<Vec<CompactDeparture>>,
    total_departures: usize,
}

impl ScheduleStoreBuilder {
    pub fn new(stop_count: usize) -> Self {
        Self {
            calendars: Vec::new(),
            strings: StringPoolBuilder::new(),
            platform_codes: StringPoolBuilder::new(),
            trips: Vec::new(),
            trip_dedup: HashMap::new(),
            groups: vec![Vec::new(); stop_count],
            total_departures: 0,
        }
    }

    #[inline]
    pub fn departure_count(&self) -> usize {
        self.total_departures
    }

    #[allow(clippy::too_many_arguments)]
    pub fn intern_trip(
        &mut self,
        feed_id: FeedId,
        service_id: u32,
        trip_id: &str,
        route_id: Option<RouteId>,
        route_short_name: &str,
        headsign: &str,
        mode: TransitMode,
    ) -> u32 {
        let meta = TripMeta {
            feed_id,
            service_id,
            trip_id: self.strings.intern(trip_id),
            route_id,
            route_short_name: self.strings.intern(route_short_name),
            headsign: self.strings.intern(headsign),
            mode,
        };
        *self.trip_dedup.entry(meta).or_insert_with(|| {
            let index = self.trips.len() as u32;
            self.trips.push(meta);
            index
        })
    }

    pub fn intern_platform_code(&mut self, code: &str) -> Option<NonZeroU32> {
        if code.is_empty() {
            return None;
        }
        self.platform_codes
            .intern(code)
            .0
            .checked_add(1)
            .and_then(NonZeroU32::new)
    }

    #[inline]
    pub fn push_departure(
        &mut self,
        stop_id: CanonicalStopId,
        trip_index: u32,
        departure_sec: u32,
        arrival_sec: u32,
        platform_code: Option<NonZeroU32>,
    ) {
        let dwell_sec = departure_sec
            .saturating_sub(arrival_sec)
            .min(u16::MAX as u32) as u16;
        if let Some(group) = self.groups.get_mut(stop_id.0 as usize) {
            group.push(CompactDeparture {
                trip_index,
                departure_sec,
                platform_code,
                dwell_sec,
            });
            self.total_departures += 1;
        }
    }

    pub fn finalize(mut self) -> ScheduleStore {
        self.calendars
            .sort_unstable_by_key(|calendar| calendar.service_id);
        for calendar in &mut self.calendars {
            calendar.added_dates.sort_unstable();
            calendar.added_dates.dedup();
            calendar.removed_dates.sort_unstable();
            calendar.removed_dates.dedup();
        }
        for group in &mut self.groups {
            group.sort_unstable_by_key(|compact_departure| compact_departure.departure_sec);
        }
        ScheduleStore {
            calendars: self.calendars.into_boxed_slice(),
            strings: self.strings.finalize(),
            platform_codes: self.platform_codes.finalize(),
            trips: self.trips.into_boxed_slice(),
            departures_by_stop: Csr::from_vecs(self.groups),
        }
    }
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

    pub fn from_grouped(mut calendars: Vec<ServiceCalendar>, groups: Vec<Vec<Departure>>) -> Self {
        calendars.sort_unstable_by_key(|calendar| calendar.service_id);
        let mut strings = StringPoolBuilder::new();
        let mut platform_codes = StringPoolBuilder::new();
        let mut trips: Vec<TripMeta> = Vec::new();
        let mut trip_dedup: HashMap<TripMeta, u32> = HashMap::new();

        let mut compact_groups: Vec<Vec<CompactDeparture>> = Vec::with_capacity(groups.len());
        for group in groups {
            let mut compact_group: Vec<CompactDeparture> = Vec::with_capacity(group.len());
            for departure in group {
                let meta = TripMeta {
                    feed_id: departure.feed_id,
                    service_id: departure.service_id,
                    trip_id: strings.intern(&departure.trip_id),
                    route_id: departure.route_id,
                    route_short_name: strings.intern(&departure.route_short_name),
                    headsign: strings.intern(&departure.headsign),
                    mode: departure.mode,
                };
                let trip_index = *trip_dedup.entry(meta).or_insert_with(|| {
                    let index = trips.len() as u32;
                    trips.push(meta);
                    index
                });

                let platform_code = departure
                    .platform_code
                    .as_deref()
                    .filter(|code| !code.is_empty())
                    .and_then(|code| {
                        platform_codes
                            .intern(code)
                            .0
                            .checked_add(1)
                            .and_then(NonZeroU32::new)
                    });
                let dwell_sec = departure
                    .departure_sec
                    .saturating_sub(departure.arrival_sec)
                    .min(u16::MAX as u32) as u16;
                compact_group.push(CompactDeparture {
                    trip_index,
                    departure_sec: departure.departure_sec,
                    dwell_sec,
                    platform_code,
                });
            }
            compact_group.sort_unstable_by_key(|compact_departure| compact_departure.departure_sec);
            compact_groups.push(compact_group);
        }

        Self {
            calendars: calendars.into_boxed_slice(),
            strings: strings.finalize(),
            platform_codes: platform_codes.finalize(),
            trips: trips.into_boxed_slice(),
            departures_by_stop: Csr::from_vecs(compact_groups),
        }
    }

    fn materialize(&self, compact_departure: CompactDeparture, subtract_day: bool) -> Departure {
        let trip = self.trips[compact_departure.trip_index as usize];
        let departure_sec = if subtract_day {
            compact_departure.departure_sec.saturating_sub(86_400)
        } else {
            compact_departure.departure_sec
        };
        Departure {
            feed_id: trip.feed_id,
            service_id: trip.service_id,
            trip_id: self.strings.get(trip.trip_id).to_string(),
            route_id: trip.route_id,
            route_short_name: self.strings.get(trip.route_short_name).to_string(),
            headsign: self.strings.get(trip.headsign).to_string(),
            mode: trip.mode,
            departure_sec,
            arrival_sec: departure_sec.saturating_sub(compact_departure.dwell_sec as u32),
            platform_code: compact_departure
                .platform_code
                .map(|id| self.platform_codes.get(StrId(id.get() - 1)).to_string()),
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
        let mut min_date = u32::MAX;
        let mut max_date = 0u32;
        for calendar in self.calendars.iter() {
            if calendar.start_date > 0 {
                min_date = min_date.min(calendar.start_date);
                max_date = max_date.max(calendar.end_date);
            }
            if let Some(&first) = calendar.added_dates.first() {
                min_date = min_date.min(first);
            }
            if let Some(&last) = calendar.added_dates.last() {
                max_date = max_date.max(last);
            }
        }
        if min_date <= max_date && max_date > 0 {
            Some((min_date, max_date))
        } else {
            None
        }
    }

    fn service_active(&self, service_id: u32, date: CalendarDate) -> bool {
        // If no calendars were loaded (e.g. simple test store), treat all services as active
        if self.calendars.is_empty() {
            return true;
        }
        if let Some(calendar) = self.calendars.get(service_id as usize)
            && calendar.service_id == service_id
        {
            return calendar.is_active_on(date);
        }
        self.calendars
            .binary_search_by_key(&service_id, |calendar| calendar.service_id)
            .ok()
            .is_some_and(|index| self.calendars[index].is_active_on(date))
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
        let yesterday_from = from_sec.saturating_add(86_400);
        let yesterday_end = end_sec.saturating_add(86_400);
        let start = slice.partition_point(|departure| departure.departure_sec < yesterday_from);
        for &departure in &slice[start..] {
            if departure.departure_sec > yesterday_end {
                break;
            }
            let service_id = self.trips[departure.trip_index as usize].service_id;
            if self.service_active(service_id, prev_date) {
                results.push(self.materialize(departure, true));
                if results.len() >= limit {
                    break;
                }
            }
        }

        // 2. Today's active services in `[from_sec, end_sec]`
        let start = slice.partition_point(|departure| departure.departure_sec < from_sec);
        for &departure in &slice[start..] {
            if departure.departure_sec > end_sec {
                break;
            }
            let service_id = self.trips[departure.trip_index as usize].service_id;
            if self.service_active(service_id, date) {
                results.push(self.materialize(departure, false));
                if results.len() >= limit * 2 {
                    break;
                }
            }
        }

        results.sort_unstable_by_key(|departure| departure.departure_sec);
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
        let date = CalendarDate::new(2026, 12, 17).unwrap();
        assert_eq!(date.to_yyyymmdd(), 20261217);
        assert_eq!(CalendarDate::from_yyyymmdd(20261217), Some(date));
        assert_eq!(date.weekday_from_monday(), 3);
    }
}
