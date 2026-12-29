//! Cron schedules of `cron` triggers: five numeric fields, evaluated in UTC. Pure: the caller
//! passes the time.

const DAY: u64 = 86_400;

/// `minute hour day-of-month month day-of-week`; bit `n` of a field is set when `n` matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    minute: u64,
    hour: u64,
    dom: u64,
    month: u64,
    dow: u64,
    /// both day fields are restricted: a day matches when either of them does, as in cron
    either_day: bool,
}

impl Schedule {
    /// Each field is a comma list of `*`, `n` or `a-b`, each with an optional `/step`. Day of
    /// week is 0-7, Sunday is 0 and 7. Names (`MON`) and `@daily` are not supported.
    pub fn parse(text: &str) -> Result<Self, String> {
        let fields: Vec<&str> = text.split_whitespace().collect();
        let [minute, hour, dom, month, dow] = fields[..] else {
            return Err(format!(
                "schedule `{text}`: expected 5 fields, got {}",
                fields.len()
            ));
        };
        let days = field(dow, 0, 7)?;
        Ok(Self {
            minute: field(minute, 0, 59)?,
            hour: field(hour, 0, 23)?,
            dom: field(dom, 1, 31)?,
            month: field(month, 1, 12)?,
            dow: days | (days >> 7),
            either_day: !dom.starts_with('*') && !dow.starts_with('*'),
        })
    }

    /// Whether the minute of `unix` (seconds) is scheduled.
    fn matches(&self, unix: u64) -> bool {
        let has = |set: u64, n: u64| set >> n & 1 == 1;
        let days = unix / DAY;
        let (month, dom) = month_day(days);
        // 1970-01-01 was a Thursday
        let (dom, dow) = (has(self.dom, dom), has(self.dow, (days + 4) % 7));
        has(self.minute, unix / 60 % 60)
            && has(self.hour, unix / 3600 % 24)
            && has(self.month, month)
            && if self.either_day {
                dom || dow
            } else {
                dom && dow
            }
    }

    /// The last scheduled minute in `(since, until]`, unix seconds. Looks back one day at most:
    /// an older slot is dropped.
    pub fn latest(&self, since: u64, until: u64) -> Option<u64> {
        let floor = since.max(until.saturating_sub(DAY));
        let mut t = until / 60 * 60;
        while t > floor {
            if self.matches(t) {
                return Some(t);
            }
            t -= 60;
        }
        None
    }
}

fn field(text: &str, lo: u64, hi: u64) -> Result<u64, String> {
    let bad = || format!("schedule field `{text}`: expected values {lo}-{hi}");
    let num = |s: &str| s.parse::<u64>().map_err(|_| bad());
    let mut set = 0;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, Some(num(s)?)),
            None => (part, None),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (lo, hi),
            Some((a, b)) => (num(a)?, num(b)?),
            // `5/15` runs from 5 to the end of the field
            None if step.is_some() => (num(range)?, hi),
            None => (num(range)?, num(range)?),
        };
        let step = step.unwrap_or(1);
        if from < lo || to > hi || from > to || step == 0 || step > hi {
            return Err(bad());
        }
        let mut n = from;
        while n <= to {
            set |= 1 << n;
            n += step;
        }
    }
    Ok(set)
}

/// (month, day of month) of a day counted from 1970-01-01 (civil_from_days, Howard Hinnant).
fn month_day(days: u64) -> (u64, u64) {
    let doe = (days + 719_468) % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (month, doy - (153 * mp + 2) / 5 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> u64 {
        crate::time::secs(s).expect("rfc3339") as u64
    }

    fn matches(schedule: &str, time: &str) -> bool {
        Schedule::parse(schedule).expect(schedule).matches(at(time))
    }

    #[test]
    fn fields_match() {
        // 2026-12-28 is a Monday
        for (schedule, time, want) in [
            ("0 3 * * *", "2026-12-28T03:00:59Z", true),
            ("0 3 * * *", "2026-12-28T03:01:00Z", false),
            ("*/15 * * * *", "2026-12-28T10:45:00Z", true),
            ("*/15 * * * *", "2026-12-28T10:46:00Z", false),
            ("5/20 * * * *", "2026-12-28T10:25:00Z", true),
            ("0 9-17,20 * * 1-5", "2026-12-28T20:00:00Z", true),
            ("0 9-17,20 * * 1-5", "2026-12-27T20:00:00Z", false),
            ("0 0 * * 7", "2026-12-27T00:00:00Z", true),
            ("0 0 * * 0", "2026-12-27T00:00:00Z", true),
            ("0 0 29 2 *", "2028-02-29T00:00:00Z", true),
            // both day fields set: either is enough
            ("0 0 1 * 1", "2026-12-28T00:00:00Z", true),
            ("0 0 1 * 1", "2026-12-01T00:00:00Z", true),
            ("0 0 1 * 1", "2026-12-02T00:00:00Z", false),
        ] {
            assert_eq!(matches(schedule, time), want, "{schedule} at {time}");
        }
    }

    #[test]
    fn invalid_schedules() {
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "* * * * MON",
            "@daily",
            "1, * * * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn latest_slot_of_the_window() {
        let s = Schedule::parse("0 3 * * *").expect("valid");
        let slot = at("2026-12-28T03:00:00Z");
        assert_eq!(s.latest(slot - 1, slot), Some(slot));
        assert_eq!(s.latest(slot, slot + 3600), None, "already seen");
        assert_eq!(s.latest(slot - 7200, slot + 3600), Some(slot));
        // several missed slots are one; one older than a day is dropped
        assert_eq!(s.latest(slot - 5 * DAY, slot + 60), Some(slot));
        let weekly = Schedule::parse("0 3 * * 1").expect("valid");
        assert_eq!(weekly.latest(slot - 60, slot + 2 * DAY), None);
    }
}
