//! The viewer's sun: when it rises and sets, worked out from their time zone
//! alone. Every reader of the day's or the night's hours takes them from here.

use std::f32::consts::TAU;
use std::time::{Duration, SystemTime};

use jiff::civil::{Time, date};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::RADIANS_PER_DEGREE;

/// The mean solar hour the sun is highest at.
pub(super) const NOON_H: f32 = 12.0;
/// The Earth's axial tilt, in degrees.
const AXIAL_TILT: f32 = 23.44;
/// The first year a country kept daylight saving
/// (<https://en.wikipedia.org/wiki/Daylight_saving_time#Adoption>).
const FIRST_DST_YEAR: i16 = 1916;
/// The latitude, north or south, a zone is taken to lie at once it has kept
/// daylight saving for [`DST_YEARS`]: about the median of the zones that keep it
/// today, by the tz database's `zone.tab`.
const DST_LATITUDE: f32 = 45.0;
/// The years of daylight saving that make it a zone's habit: a zone with fewer
/// lies nearer the equator by its share of them, since a wartime's few say
/// little.
const DST_YEARS: f32 = 20.0;

/// Where a time zone puts its viewer. Working it out reads a century of the
/// zone's history, so the skies a frame looks ahead at share the frame's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Place {
    /// How far its mean solar time runs ahead of UTC, in seconds.
    mean_time: i64,
    /// Northward, in radians.
    latitude: f32,
}

impl Place {
    /// The viewer's, by their zone's history up to `now`.
    pub(crate) fn of_viewer(now: SystemTime) -> Self {
        Self::under(crate::localclock::offset_at, now)
    }

    /// The place of the zone `offset_at` reads, by its history up to `now`. The
    /// tz database models the time before standard time as local mean time
    /// (<https://data.iana.org/time-zones/theory.html>), so a zone's first
    /// offset is its meridian's, which no clock change since moves. A zone with
    /// no such record is put on its first offset's meridian.
    pub(crate) fn under(offset_at: impl Fn(Timestamp) -> Offset, now: SystemTime) -> Self {
        Self {
            mean_time: offset_at(Timestamp::MIN).seconds().into(),
            latitude: latitude(offset_at, now),
        }
    }

    pub(crate) fn sun(self, now: SystemTime) -> SolarTime {
        const DAY_S: i64 = 24 * 60 * 60;
        let utc = crate::localclock::timestamp(now);
        let since_midnight = (utc.as_second() + self.mean_time).rem_euclid(DAY_S);
        let midnight =
            now - SignedDuration::new(since_midnight, utc.subsec_nanosecond()).unsigned_abs();
        SolarTime {
            now,
            midnight,
            hour: (since_midnight / 60) as f32 / 60.0,
            latitude: self.latitude,
            half_day: half_up(self.latitude, midnight + hours(NOON_H), 0.0),
        }
    }
}

/// An instant in the viewer's mean solar time, whose noon is the middle of the
/// day whatever their clock reads, and how long that day is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SolarTime {
    pub(crate) now: SystemTime,
    /// When its solar day began.
    midnight: SystemTime,
    /// To the minute, 0..24.
    pub(crate) hour: f32,
    latitude: f32,
    /// From sunrise to noon, and from noon to sunset, by where the sun stands
    /// at noon.
    half_day: f32,
}

impl SolarTime {
    pub(crate) fn at(now: SystemTime) -> Self {
        Place::of_viewer(now).sun(now)
    }

    pub(crate) fn rise(self) -> f32 {
        NOON_H - self.half_day
    }

    pub(crate) fn set(self) -> f32 {
        NOON_H + self.half_day
    }

    /// From the moon's rise to its highest, and from there to its setting, when
    /// it is `turn` of its month past new.
    pub(crate) fn moon_half_up(self, turn: f32) -> f32 {
        half_up(self.latitude, self.now, turn)
    }

    pub(crate) fn is_day(self) -> bool {
        (self.rise()..self.set()).contains(&self.hour)
    }

    /// When the sun sets on this solar day.
    pub(crate) fn sunset(self) -> SystemTime {
        self.instant(self.set())
    }

    fn instant(self, hour: f32) -> SystemTime {
        self.midnight + hours(hour)
    }
}

fn hours(hours: f32) -> Duration {
    Duration::from_secs_f32(hours * 3600.0)
}

/// How far north the zone `offset_at` reads is taken to lie, in radians, by the
/// years up to `now` its clock ran ahead in July (the north's summer) less those
/// it ran ahead in January: its offsets tell its latitude no other way, and its
/// name only through a table of places.
fn latitude(offset_at: impl Fn(Timestamp) -> Offset, now: SystemTime) -> f32 {
    let first_of = |year, month| {
        let start = date(year, month, 1).to_datetime(Time::MIN);
        offset_at(Offset::UTC.to_timestamp(start).expect("a year of jiff's"))
    };
    let this_year = Offset::UTC
        .to_datetime(crate::localclock::timestamp(now))
        .year();
    let years: i32 = (FIRST_DST_YEAR..=this_year)
        .map(|year| (first_of(year, 7).seconds() - first_of(year, 1).seconds()).signum())
        .sum();
    DST_LATITUDE * RADIANS_PER_DEGREE * (years as f32 / DST_YEARS).clamp(-1.0, 1.0)
}

/// Half the time a body is up at `latitude`, in hours
/// (<https://en.wikipedia.org/wiki/Sunrise_equation>): see [`declination`] for
/// which body.
fn half_up(latitude: f32, now: SystemTime, turn: f32) -> f32 {
    let half = libm::acosf(-libm::tanf(latitude) * libm::tanf(declination(now, turn)));
    half / TAU * 24.0
}

/// How far north a body stands overhead at `now`, in radians: the sun at a
/// `turn` of 0 (<https://en.wikipedia.org/wiki/Position_of_the_Sun#Calculations>),
/// else the moon that far round its month. That is how far round the year it
/// stands ahead of the sun (<https://en.wikipedia.org/wiki/Lunar_phase>).
fn declination(now: SystemTime, turn: f32) -> f32 {
    /// The December solstice falls this long before the new year.
    const SOLSTICE_LEAD_DAYS: f32 = 10.0;
    const YEAR_DAYS: f32 = 365.242_5;
    let years = (super::unix_days(now) + SOLSTICE_LEAD_DAYS) / YEAR_DAYS + turn;
    -AXIAL_TILT * RADIANS_PER_DEGREE * libm::cosf(TAU * years)
}

/// When the sun rises and sets in the unit tests' zone, whose clock reads its
/// own mean solar time: the same hours every day, since it has no history.
#[cfg(test)]
pub(crate) fn test_hours() -> (f32, f32) {
    let sun = SolarTime::at(SystemTime::UNIX_EPOCH);
    (sun.rise(), sun.set())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sky::{SYNODIC_DAYS, moon_arc};
    use jiff::civil::{Date, time};
    use jiff::tz::TimeZone;

    /// `zone`'s place and its sun at noon on `day`.
    fn noon_in(zone: &TimeZone, day: Date) -> (Place, SolarTime) {
        let noon = zone
            .to_timestamp(day.to_datetime(time(12, 0, 0, 0)))
            .expect("a noon");
        let now = SystemTime::try_from(noon).expect("inside the system clock's range");
        let place = Place::under(|t| zone.to_offset(t), now);
        (place, place.sun(now))
    }

    /// What `zone`'s clock reads at sunrise and sunset on `day`, to the second.
    fn sun_on(zone: &TimeZone, day: Date) -> [Time; 2] {
        let (_, sun) = noon_in(zone, day);
        [sun.rise(), sun.set()].map(|hour| {
            zone.to_datetime(crate::localclock::timestamp(sun.instant(hour)))
                .time()
                .round(jiff::Unit::Second)
                .expect("a whole second")
        })
    }

    fn zone(name: &str) -> TimeZone {
        jiff::tz::db().get(name).expect("a zone jiff knows")
    }

    /// The sun follows the season, the hemisphere and the clock's distance from
    /// the sun. The hours are NOAA's "General Solar Position Calculations"
    /// (<https://gml.noaa.gov/grad/solcalc/solareqns.PDF>) at each zone's
    /// coordinates in the tz database's `zone.tab`.
    #[test]
    fn the_sun_rises_and_sets_near_its_true_hours() {
        const NEAR_MINUTES: i64 = 45;
        let (june, december) = (date(2026, 6, 21), date(2026, 12, 21));
        for (name, day, rise, set) in [
            // Far north, by a century of daylight saving.
            ("Europe/London", june, (4, 43), (21, 21)),
            // South.
            ("Australia/Sydney", june, (7, 0), (16, 53)),
            // North by only a few years of it.
            ("Asia/Shanghai", december, (6, 49), (16, 56)),
            // A clock an hour ahead of its meridian.
            ("Asia/Singapore", june, (7, 0), (19, 12)),
        ] {
            for (seen, (h, m)) in sun_on(&zone(name), day).into_iter().zip([rise, set]) {
                let off = seen.duration_since(time(h, m, 0, 0)).as_mins().abs();
                assert!(
                    off <= NEAR_MINUTES,
                    "{name} on {day}: {seen}, {off} min from {h}:{m:02}"
                );
            }
        }
    }

    /// A day has one sunset, whenever in it that is asked: near an equinox,
    /// when each day's differs most from the next's.
    #[test]
    fn a_day_has_one_sunset() {
        let (place, noon) = noon_in(&zone("Europe/London"), date(2026, 3, 21));
        let asked_at = |hour| place.sun(noon.instant(hour) + Duration::from_millis(1_500));
        for hour in [1.0, 23.0] {
            assert_eq!(asked_at(hour).sunset(), noon.sunset(), "asked at {hour}");
        }
    }

    /// A zone with no history says nothing of where its sun stands, so its day
    /// is the equator's on its own meridian: at a solstice, when any other
    /// latitude's day is longer or shorter.
    #[test]
    fn a_zone_with_no_history_has_the_equators_day() {
        let zone = TimeZone::fixed(Offset::from_hours(-7).expect("a real offset"));
        assert_eq!(
            sun_on(&zone, date(2026, 6, 21)),
            [time(6, 0, 0, 0), time(18, 0, 0, 0)]
        );
    }

    /// A full moon keeps the night's hours on the year's longest night. A first
    /// quarter at the spring equinox keeps the June sun's hours, a quarter of a
    /// day behind.
    #[test]
    fn the_moon_keeps_its_phases_hours() {
        const MINUTE_H: f32 = 1.0 / 60.0;
        let london = zone("Europe/London");
        let holds = |day, turn: f32, (rise, set): (f32, f32)| {
            let (place, noon) = noon_in(&london, day);
            let arc = |h| moon_arc(place.sun(noon.instant(h)), turn * SYNODIC_DAYS);
            for (hour, end) in [(rise + 2.0 * MINUTE_H, 0.0), (set - 2.0 * MINUTE_H, 1.0)] {
                let near = arc(hour).is_some_and(|t| (t - end).abs() < 0.01);
                assert!(near, "{day}, {turn} round: {:?} at {hour}", arc(hour));
            }
        };
        let december = date(2026, 12, 21);
        let (_, low) = noon_in(&london, december);
        holds(december, 0.5, (low.set(), low.rise() + 24.0));
        let (_, high) = noon_in(&london, date(2026, 6, 21));
        holds(
            date(2026, 3, 21),
            0.25,
            (high.rise() + 6.0, high.set() + 6.0),
        );
    }
}
