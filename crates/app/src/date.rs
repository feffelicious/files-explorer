//! Dates as text. They are those of the time zone of this PC.

use std::time::SystemTime;

const DAY: u64 = 864_000_000_000;
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A time as a Windows FILETIME.
pub fn filetime(time: SystemTime) -> u64 {
    let since = time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000
}

/// Days since 1601, here.
pub fn day(filetime: u64) -> u64 {
    fx_volume::to_local(filetime) / DAY
}

/// Year, month and day, by Howard Hinnant's algorithm.
fn civil(day: u64) -> Option<(i64, usize, i64)> {
    let days = day as i64 - 134_774;
    if days > 200_000 {
        return None;
    }
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    Some((yoe + era * 400 + i64::from(month <= 2), month as usize, doy - (153 * mp + 2) / 5 + 1))
}

/// A FILETIME as year, month and day.
pub fn date_text(filetime: u64) -> Option<String> {
    let (year, month, day) = civil(day(filetime)).filter(|_| filetime != 0)?;
    Some(format!("{year}-{month:02}-{day:02}"))
}

/// The same with the time of day. `local` is what the clocks here showed.
pub fn with_time(filetime: u64, local: u64) -> Option<String> {
    let (year, month, day) = civil(local / DAY).filter(|_| filetime != 0)?;
    let seconds = local % DAY / 10_000_000;
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    Some(format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}"))
}

/// A FILETIME in words, to go after "since". The time of day only matters if
/// it was not long ago.
pub fn in_words(filetime: u64, now: u64) -> String {
    let (then, today) = (day(filetime), day(now));
    let minutes = fx_volume::to_local(filetime) % DAY / (DAY / 1440);
    let clock = format!("{:02}:{:02}", minutes / 60, minutes % 60);
    match (today.checked_sub(then), civil(then), civil(today)) {
        (Some(0), ..) => format!("today, {clock}"),
        (Some(1), ..) => format!("yesterday, {clock}"),
        (_, Some((year, month, day)), Some((this_year, ..))) if year == this_year => {
            format!("{day} {}", MONTHS[month - 1])
        }
        (_, Some((year, month, day)), _) => format!("{day} {} {year}", MONTHS[month - 1]),
        _ => "some time ago".to_owned(),
    }
}

/// Only what fits on an axis.
pub fn in_short(filetime: u64) -> String {
    civil(day(filetime)).map_or(String::new(), |(_, month, day)| format!("{day} {}", &MONTHS[month - 1][..3]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_read_well() {
        assert_eq!(date_text(116_444_736_000_000_000).unwrap(), "1970-01-01");
        assert_eq!(date_text(133_536_384_000_000_000).unwrap(), "2024-02-29");
        assert_eq!(date_text(0), None);
        assert_eq!(date_text(u64::MAX), None);
        let epoch = filetime(SystemTime::UNIX_EPOCH);
        assert_eq!(date_text(epoch).unwrap(), "1970-01-01");
        // 5 March 1970, 14:07.
        let now = epoch + 63 * DAY + (14 * 60 + 7) * (DAY / 1440);
        let before = |days: u64| in_words(now - days * DAY, now);
        assert_eq!(before(0), "today, 14:07");
        assert_eq!(before(1), "yesterday, 14:07");
        assert_eq!((before(2), before(63)), ("3 March".into(), "1 January".into()));
        assert_eq!(before(64), "31 December 1969");
        assert_eq!((in_short(now), in_short(epoch - DAY)), ("5 Mar".into(), "31 Dec".into()));
    }
}
