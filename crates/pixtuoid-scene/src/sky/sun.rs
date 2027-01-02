//! The viewer's sun: when it rises and sets, worked out from their time zone
//! alone. Every reader of the day's or the night's hours takes them from here.

use std::f32::consts::{PI, TAU};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use jiff::civil::{Time, date};
use jiff::tz::Offset;

/// In radians.
const DEGREE: f32 = PI / 180.0;
/// The mean solar hour the sun is highest at.
const NOON_H: f32 = 12.0;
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
const _: () = assert!(
    DST_LATITUDE + AXIAL_TILT < 90.0,
    "the sun rises and sets every day at every latitude a zone is given"
);

/// An instant in the viewer's mean solar time, whose noon is the middle of the
/// day whatever their clock reads, and how long that day is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SolarTime {
    /// To the minute, 0..24.
    pub(crate) hour: f32,
    /// From sunrise to noon, and from noon to sunset.
    half_day: f32,
}

impl SolarTime {
    pub(crate) fn at(now: SystemTime) -> Self {
        Self::under(crate::localclock::offset_at, now)
    }

    /// `now` under the zone `offset_at` reads. Its earliest offset is its local
    /// mean time, so the clock changes since, daylight saving too, never move
    /// the sun.
    fn under(offset_at: impl Fn(Timestamp) -> Offset, now: SystemTime) -> Self {
        const MINUTE_S: i64 = 60;
        const DAY_MINUTES: i64 = 24 * 60;
        let now = Timestamp::try_from(now).expect("a clock reading is inside jiff's calendar");
        let mean_time = now.as_second() + i64::from(offset_at(Timestamp::MIN).seconds());
        let minute = mean_time.div_euclid(MINUTE_S).rem_euclid(DAY_MINUTES);
        // The sunrise equation (<https://en.wikipedia.org/wiki/Sunrise_equation>).
        let (latitude, tilt) = (latitude(offset_at, now), declination(now));
        let half_day = libm::acosf(-libm::tanf(latitude) * libm::tanf(tilt));
        Self {
            hour: minute as f32 / 60.0,
            half_day: half_day / TAU * 24.0,
        }
    }

    pub(crate) fn rise(self) -> f32 {
        NOON_H - self.half_day
    }

    pub(crate) fn set(self) -> f32 {
        NOON_H + self.half_day
    }

    /// The night's length, in hours.
    pub(crate) fn night(self) -> f32 {
        24.0 - 2.0 * self.half_day
    }

    pub(crate) fn is_day(self) -> bool {
        (self.rise()..self.set()).contains(&self.hour)
    }

    /// When the sun sets on the solar day of `now`, the instant this reads.
    pub(crate) fn sunset(self, now: SystemTime) -> SystemTime {
        self.instant(self.set(), now)
    }

    fn instant(self, hour: f32, now: SystemTime) -> SystemTime {
        let since_midnight = |h: f32| Duration::from_secs_f32(h * 3600.0);
        now - since_midnight(self.hour) + since_midnight(hour)
    }
}

/// How far north the zone `offset_at` reads is taken to lie, in radians, by the
/// years up to `now` its clock ran ahead in July (the north's summer) less those
/// it ran ahead in January: nothing else in a zone tells its latitude.
fn latitude(offset_at: impl Fn(Timestamp) -> Offset, now: Timestamp) -> f32 {
    let first_of = |year, month| {
        let start = date(year, month, 1).to_datetime(Time::MIN);
        offset_at(Offset::UTC.to_timestamp(start).expect("a year of jiff's"))
    };
    let years: i32 = (FIRST_DST_YEAR..=Offset::UTC.to_datetime(now).year())
        .map(|year| (first_of(year, 7).seconds() - first_of(year, 1).seconds()).signum())
        .sum();
    DST_LATITUDE * DEGREE * (years as f32 / DST_YEARS).clamp(-1.0, 1.0)
}

/// How far north the sun stands overhead at `now`, in radians
/// (<https://en.wikipedia.org/wiki/Position_of_the_Sun#Calculations>).
fn declination(now: Timestamp) -> f32 {
    /// The December solstice falls this long before the new year.
    const SOLSTICE_LEAD_DAYS: f32 = 10.0;
    const YEAR_DAYS: f32 = 365.242_5;
    let days = now.as_second() as f32 / 86_400.0 + SOLSTICE_LEAD_DAYS;
    -AXIAL_TILT * DEGREE * libm::cosf(TAU * days / YEAR_DAYS)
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
    use jiff::civil::{Date, time};
    use jiff::tz::TimeZone;

    /// What `zone`'s clock reads at sunrise and sunset on `day`, to the second.
    fn sun_on(zone: &TimeZone, day: Date) -> [Time; 2] {
        let noon = zone
            .to_timestamp(day.to_datetime(time(12, 0, 0, 0)))
            .expect("a noon");
        let now = SystemTime::try_from(noon).expect("inside the system clock's range");
        let sun = SolarTime::under(|t| zone.to_offset(t), now);
        [sun.rise(), sun.set()].map(|hour| {
            let at = Timestamp::try_from(sun.instant(hour, now)).expect("inside jiff's range");
            zone.to_datetime(at)
                .time()
                .round(jiff::Unit::Second)
                .expect("a whole second")
        })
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
            ("America/New_York", june, (5, 25), (20, 30)),
            ("America/New_York", december, (7, 17), (16, 32)),
            ("Asia/Shanghai", june, (4, 50), (19, 1)),
            ("Asia/Shanghai", december, (6, 49), (16, 56)),
            ("Europe/London", june, (4, 43), (21, 21)),
            ("Europe/London", december, (8, 4), (15, 53)),
            ("Australia/Sydney", june, (7, 0), (16, 53)),
            ("Australia/Sydney", december, (5, 41), (20, 5)),
            ("Asia/Singapore", june, (7, 0), (19, 12)),
            ("Asia/Singapore", december, (7, 1), (19, 4)),
        ] {
            let zone = jiff::tz::db().get(name).expect("a zone jiff knows");
            for (seen, (h, m)) in sun_on(&zone, day).into_iter().zip([rise, set]) {
                let off = seen.duration_since(time(h, m, 0, 0)).as_mins().abs();
                assert!(
                    off <= NEAR_MINUTES,
                    "{name} on {day}: {seen}, {off} min from {h}:{m:02}"
                );
            }
        }
    }

    /// A zone with no history says nothing of where its sun stands, so its day
    /// is the equator's on its own meridian, in every season.
    #[test]
    fn a_zone_with_no_history_has_an_equal_day_all_year() {
        let zone = TimeZone::fixed(Offset::from_hours(-7).expect("a real offset"));
        for day in [date(2026, 6, 21), date(2026, 12, 21)] {
            assert_eq!(
                sun_on(&zone, day),
                [time(6, 0, 0, 0), time(18, 0, 0, 0)],
                "{day}"
            );
        }
    }
}
