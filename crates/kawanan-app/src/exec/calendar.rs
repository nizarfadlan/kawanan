//! Market sessions: when orders may be opened and which daily bar is the signal.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::Asia::Jakarta;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Closed,
    /// `open_at` is the session open of the current day (the opening window counts from it).
    Open {
        open_at: DateTime<Utc>,
    },
}

pub trait MarketCalendar: Send + Sync {
    /// Trading date `now` belongs to (UTC date for crypto, WIB date for IDX).
    fn session_date(&self, now: DateTime<Utc>) -> NaiveDate;
    fn session(&self, now: DateTime<Utc>) -> SessionState;
    /// Latest session whose daily bar is complete at `now`.
    fn signal_session(&self, now: DateTime<Utc>) -> NaiveDate;
}

pub struct CryptoCalendar;

impl MarketCalendar for CryptoCalendar {
    fn session_date(&self, now: DateTime<Utc>) -> NaiveDate {
        now.date_naive()
    }

    fn session(&self, now: DateTime<Utc>) -> SessionState {
        SessionState::Open {
            open_at: Utc.from_utc_datetime(&now.date_naive().and_time(NaiveTime::MIN)),
        }
    }

    /// A daily bar completes one minute after its UTC close (the same settling minute as the research loader).
    fn signal_session(&self, now: DateTime<Utc>) -> NaiveDate {
        (now - Duration::seconds(60))
            .date_naive()
            .pred_opt()
            .expect("date in range")
    }
}

pub struct IdxCalendar;

impl IdxCalendar {
    fn local(date: NaiveDate, h: u32, m: u32) -> DateTime<Utc> {
        Jakarta
            .from_local_datetime(&date.and_hms_opt(h, m, 0).expect("valid time"))
            .single()
            .expect("Jakarta has no DST")
            .with_timezone(&Utc)
    }

    /// Regular-market hours: Mon-Thu 09:00-12:00 and 13:30-15:49, Fri 09:00-11:30 and 14:00-15:49 (WIB).
    fn windows(date: NaiveDate) -> [(DateTime<Utc>, DateTime<Utc>); 2] {
        let (am_end, pm_start) = if date.weekday() == Weekday::Fri {
            ((11, 30), (14, 0))
        } else {
            ((12, 0), (13, 30))
        };
        [
            (
                Self::local(date, 9, 0),
                Self::local(date, am_end.0, am_end.1),
            ),
            (
                Self::local(date, pm_start.0, pm_start.1),
                Self::local(date, 15, 49),
            ),
        ]
    }
}

impl MarketCalendar for IdxCalendar {
    fn session_date(&self, now: DateTime<Utc>) -> NaiveDate {
        now.with_timezone(&Jakarta).date_naive()
    }

    fn session(&self, now: DateTime<Utc>) -> SessionState {
        let date = self.session_date(now);
        if !idx::holidays::is_trading_day(date) {
            return SessionState::Closed;
        }
        let w = Self::windows(date);
        if w.iter().any(|(s, e)| *s <= now && now < *e) {
            SessionState::Open { open_at: w[0].0 }
        } else {
            SessionState::Closed
        }
    }

    fn signal_session(&self, now: DateTime<Utc>) -> NaiveDate {
        idx::holidays::latest_session(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn crypto_signal_is_previous_day_after_settling_minute() {
        let c = CryptoCalendar;
        let d = |s| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(
            c.signal_session(utc("2026-12-04T00:00:30Z")),
            d("2026-12-02")
        );
        assert_eq!(
            c.signal_session(utc("2026-12-04T00:01:00Z")),
            d("2026-12-03")
        );
        assert_eq!(c.session_date(utc("2026-12-04T00:01:00Z")), d("2026-12-04"));
    }

    #[test]
    fn idx_sessions_follow_regular_hours() {
        let c = IdxCalendar;
        // Mon 2026-12-07 (WIB = UTC+7)
        assert_eq!(c.session(utc("2026-12-07T01:00:00Z")), SessionState::Closed); // 08:00 WIB
        assert!(
            matches!(c.session(utc("2026-12-07T02:05:00Z")), SessionState::Open { open_at } if open_at == utc("2026-12-07T02:00:00Z"))
        );
        assert_eq!(c.session(utc("2026-12-07T05:15:00Z")), SessionState::Closed); // 12:15 lunch
        assert!(matches!(
            c.session(utc("2026-12-07T07:00:00Z")),
            SessionState::Open { .. }
        )); // 14:00
        assert_eq!(c.session(utc("2026-12-07T08:50:00Z")), SessionState::Closed); // 15:50
        assert_eq!(c.session(utc("2026-12-05T03:00:00Z")), SessionState::Closed); // Saturday
        // Friday: 11:45 WIB is the lunch break, 13:45 is still closed.
        assert_eq!(c.session(utc("2026-12-11T04:45:00Z")), SessionState::Closed);
        assert_eq!(c.session(utc("2026-12-11T06:45:00Z")), SessionState::Closed);
    }
}
