//! When a schedule is due next, by a clock on the wall that can leave an hour out
//! or show it twice.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTimeEx;

use crate::plans::{TimeOfDay, When};

const DAY: i64 = 24 * 60 * 60;
/// Every `When` that may be saved is due within that many days: from the 1st of
/// a month to the end of the next one.
const LOOK_AHEAD: i64 = 62;
/// For one that is never due. No clock gets there.
const NEVER: Duration = Duration::from_secs(1000 * 365 * DAY as u64);

/// What a clock on the wall and a calendar beside it show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    /// 0 is Monday. Which day it is follows from the date, so this is only read.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl Local {
    /// What is shown that many seconds after 1970 began on the same wall.
    pub fn after_epoch(seconds: i64) -> Local {
        let days = seconds.div_euclid(DAY);
        let of_day = seconds.rem_euclid(DAY);
        // Counted in eras of 400 years that begin on 1 March, so that the day that
        // is not in every year is the last of its year.
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let of_era = shifted.rem_euclid(146_097);
        let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let march_month = (5 * of_year + 2) / 153;
        let month = (march_month + 2) % 12 + 1;
        Local {
            year: (era * 400 + year_of_era + i64::from(month <= 2)) as i32,
            month: month as u8,
            day: (of_year - (153 * march_month + 2) / 5 + 1) as u8,
            // 1 January 1970 was a Thursday.
            weekday: (days + 3).rem_euclid(7) as u8,
            hour: (of_day / 3600) as u8,
            minute: (of_day / 60 % 60) as u8,
            second: (of_day % 60) as u8,
        }
    }

    /// The seconds since 1970 began on the same wall. `None` if no calendar has
    /// such a day or no clock such a time.
    pub(crate) fn since_epoch(&self) -> Option<i64> {
        if !(1..=12).contains(&self.month)
            || !(1..=days_in(self.year, self.month)).contains(&self.day)
            || self.hour > 23
            || self.minute > 59
            || self.second > 59
        {
            return None;
        }
        let month = i64::from(self.month);
        let year = i64::from(self.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let year_of_era = year.rem_euclid(400);
        let of_year = (153 * ((month + 9) % 12) + 2) / 5 + i64::from(self.day) - 1;
        let of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + of_year;
        let days = era * 146_097 + of_era - 719_468;
        let of_day =
            i64::from(self.hour) * 3600 + i64::from(self.minute) * 60 + i64::from(self.second);
        Some(days * DAY + of_day)
    }
}

fn days_in(year: i32, month: u8) -> u8 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;

    /// What the clock on the wall shows at that time.
    fn local(&self, at: SystemTime) -> Local;

    /// When the clock on the wall shows this: the first time if it does so twice,
    /// and the moment it goes on if this is left out. `None` if there is no such
    /// day or time in any year.
    fn system(&self, local: &Local) -> Option<SystemTime> {
        let wanted = local.since_epoch()?;
        let shown = |utc: i64| {
            let at = UNIX_EPOCH + Duration::from_secs(utc.max(0) as u64);
            // What a clock shows is always a time there is.
            self.local(at).since_epoch().unwrap_or(utc)
        };
        // No wall is that far from UTC, so the time is between the two.
        let (mut before, mut after) = (wanted - 2 * DAY, wanted + 2 * DAY);
        let found = [before, after]
            .map(|utc| wanted - (shown(utc) - utc))
            .into_iter()
            .filter(|utc| shown(*utc) == wanted)
            .min();
        let utc = found.unwrap_or_else(|| {
            // It is left out: the first second that shows more.
            while after - before > 1 {
                let middle = before + (after - before) / 2;
                if shown(middle) < wanted {
                    before = middle;
                } else {
                    after = middle;
                }
            }
            after
        });
        u64::try_from(utc)
            .ok()
            .map(|utc| UNIX_EPOCH + Duration::from_secs(utc))
    }
}

/// The clock of the PC, in the time zone that is set there.
pub struct WindowsClock;

impl Clock for WindowsClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn local(&self, at: SystemTime) -> Local {
        let utc = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let of = Local::after_epoch(utc);
        let universal = SYSTEMTIME {
            wYear: of.year as u16,
            wMonth: of.month.into(),
            wDayOfWeek: 0,
            wDay: of.day.into(),
            wHour: of.hour.into(),
            wMinute: of.minute.into(),
            wSecond: of.second.into(),
            wMilliseconds: 0,
        };
        let mut local = SYSTEMTIME::default();
        // SAFETY: both point to a `SYSTEMTIME` of ours that outlives the call, and
        // no zone means the one that is set.
        let told =
            unsafe { SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &universal, &mut local) };
        if told == 0 {
            return of;
        }
        Local {
            year: local.wYear.into(),
            month: local.wMonth as u8,
            day: local.wDay as u8,
            // Windows counts from Sunday.
            weekday: ((local.wDayOfWeek + 6) % 7) as u8,
            hour: local.wHour as u8,
            minute: local.wMinute as u8,
            second: local.wSecond as u8,
        }
    }
}

/// The first time later than `after` at which this is due.
pub fn next(when: &When, after: SystemTime, clock: &dyn Clock) -> SystemTime {
    let today = Local {
        hour: 0,
        minute: 0,
        second: 0,
        ..clock.local(after)
    };
    let midnight = today.since_epoch().unwrap_or_default();
    (0..=LOOK_AHEAD)
        .map(|days| Local::after_epoch(midnight + days * DAY))
        .filter(|day| is_on(when, day))
        .flat_map(|day| {
            minutes_of_day(when).map(move |minute| Local {
                hour: (minute / 60) as u8,
                minute: (minute % 60) as u8,
                ..day
            })
        })
        .filter_map(|local| clock.system(&local))
        .find(|at| *at > after)
        .unwrap_or(after + NEVER)
}

/// Whether it is due on that day at all.
fn is_on(when: &When, day: &Local) -> bool {
    match when {
        When::Every { .. } | When::Daily { .. } => true,
        When::Weekly { days, .. } => days.0 & (1 << day.weekday) != 0,
        When::Monthly { day: wanted, .. } => day.day == (*wanted).min(days_in(day.year, day.month)),
    }
}

/// The minutes of such a day at which it is due, counted from midnight.
fn minutes_of_day(when: &When) -> impl Iterator<Item = u32> + use<> {
    let (first, step) = match *when {
        When::Every { minutes } => (0, minutes.max(1)),
        When::Daily { at } | When::Weekly { at, .. } | When::Monthly { at, .. } => {
            let TimeOfDay { hour, minute } = at;
            (u32::from(hour) * 60 + u32::from(minute), 24 * 60)
        }
    };
    (first..24 * 60).step_by(step as usize)
}
