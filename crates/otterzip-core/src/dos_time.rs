//! ZIP and RAR modification times.
//!
//! Both formats store a file's time as an MS-DOS date and time: the wall
//! clock of the machine that made the archive, in 2-second steps, with no
//! time zone. Windows Explorer, Info-ZIP, 7-Zip, RAR and macOS Archive
//! Utility all read and write it as *local* time, so we do too. Reading it
//! as UTC (as the backends used to) put every time off by the zone offset:
//! 9 hours in Korea.
//!
//! ZIP can also carry the real UTC instant in an extra field: the Info-ZIP
//! extended timestamp (0x5455, Unix seconds; Info-ZIP and macOS write it) or
//! the NTFS field (0x000A, FILETIME; 7-Zip and Windows write it). When one is
//! there it wins, since it doesn't depend on where the archive is opened.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{
    DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Timelike,
};

/// Extra-field tag of the Info-ZIP extended timestamp.
const EXTRA_TAG_EXTENDED_TIMESTAMP: u16 = 0x5455;
/// Extra-field tag of the NTFS times.
const EXTRA_TAG_NTFS: u16 = 0x000a;
/// Seconds from 1601-01-01 (FILETIME's epoch) to 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;

/// Decodes an MS-DOS (date, time) pair as local wall-clock time. `None` for
/// the all-zero "no time" value and for fields that aren't a real date.
pub fn dos_to_system_time(dos_date: u16, dos_time: u16) -> Option<SystemTime> {
    if dos_date == 0 && dos_time == 0 {
        return None;
    }
    let year = i32::from(dos_date >> 9) + 1980;
    let month = u32::from((dos_date >> 5) & 0x0f);
    let day = u32::from(dos_date & 0x1f);
    let hour = u32::from(dos_time >> 11);
    let minute = u32::from((dos_time >> 5) & 0x3f);
    let second = u32::from(dos_time & 0x1f) * 2;
    let wall = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, second)?;
    local_to_system_time(wall)
}

/// The instant a local wall-clock time names. A time repeated when clocks
/// go back takes the first one; a time skipped when they go forward takes
/// the instant an hour later, as Windows and macOS do.
fn local_to_system_time(wall: NaiveDateTime) -> Option<SystemTime> {
    let local = match Local.from_local_datetime(&wall) {
        LocalResult::Single(t) => t,
        LocalResult::Ambiguous(first, _) => first,
        LocalResult::None => Local
            .from_local_datetime(&(wall + chrono::Duration::hours(1)))
            .earliest()?,
    };
    from_unix_secs(local.timestamp())
}

/// Encodes `t` as an MS-DOS (time, date) pair in local wall-clock time.
/// Instants outside 1980..=2107, which the format can't hold, are clamped
/// to its first or last second.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // fields are in range
pub fn system_time_to_dos(t: SystemTime) -> (u16, u16) {
    let secs = match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
    };
    let wall = DateTime::from_timestamp(secs, 0)
        .map(|utc| utc.with_timezone(&Local).naive_local())
        .unwrap_or_default();
    let (year, month, day, hour, minute, second) = if wall.year() < 1980 {
        (1980, 1, 1, 0, 0, 0)
    } else if wall.year() > 2107 {
        (2107, 12, 31, 23, 59, 58)
    } else {
        (
            wall.year(),
            wall.month(),
            wall.day(),
            wall.hour(),
            wall.minute(),
            wall.second(),
        )
    };
    let dos_date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | (day as u16);
    let dos_time = ((hour as u16) << 11) | ((minute as u16) << 5) | ((second / 2) as u16);
    (dos_time, dos_date)
}

/// `t` as zip-rs's MS-DOS date and time, in local wall-clock time.
pub fn system_time_to_zip_datetime(t: SystemTime) -> zip::DateTime {
    let (dos_time, dos_date) = system_time_to_dos(t);
    zip::DateTime::try_from_msdos(dos_date, dos_time).unwrap_or_default()
}

/// A zip-rs entry's modification time: the UTC instant of its extended
/// timestamp or NTFS field when it has one, else its MS-DOS time as local
/// wall clock.
pub fn zip_entry_modified(zf: &zip::read::ZipFile<'_>) -> Option<SystemTime> {
    let extended = zf.extra_data_fields().find_map(|field| match field {
        zip::ExtraField::ExtendedTimestamp(ts) => ts
            .mod_time()
            .map(|s| UNIX_EPOCH + Duration::from_secs(u64::from(s))),
        zip::ExtraField::Ntfs(_) => None,
    });
    let ntfs = || {
        zf.extra_data_fields().find_map(|field| match field {
            zip::ExtraField::Ntfs(ntfs) => filetime_to_system_time(ntfs.mtime()),
            zip::ExtraField::ExtendedTimestamp(_) => None,
        })
    };
    extended.or_else(ntfs).or_else(|| {
        zf.last_modified()
            .and_then(|dt| dos_to_system_time(dt.datepart(), dt.timepart()))
    })
}

/// The UTC modification time in a raw ZIP extra-field block (central
/// directory form), if it has one: the extended timestamp first, then
/// NTFS. Reads the same fields zip-rs does, for the lenient parser.
pub fn extra_field_mtime(extra: &[u8]) -> Option<SystemTime> {
    let mut extended = None;
    let mut ntfs = None;
    let mut cursor = 0;
    while cursor + 4 <= extra.len() {
        let tag = u16::from_le_bytes([extra[cursor], extra[cursor + 1]]);
        let len = usize::from(u16::from_le_bytes([extra[cursor + 2], extra[cursor + 3]]));
        let start = cursor + 4;
        let Some(body) = extra.get(start..start + len) else {
            break;
        };
        match tag {
            // flags, then the times the flags name; the central-directory
            // copy holds only the modification time (len 5).
            EXTRA_TAG_EXTENDED_TIMESTAMP if body.len() >= 5 && (body[0] & 1 != 0 || len == 5) => {
                let secs = u32::from_le_bytes([body[1], body[2], body[3], body[4]]);
                extended = Some(UNIX_EPOCH + Duration::from_secs(u64::from(secs)));
            }
            // 4 reserved bytes, attribute tag 1, size 24, then mtime/atime/ctime.
            EXTRA_TAG_NTFS
                if len == 32
                    && u16::from_le_bytes([body[4], body[5]]) == 1
                    && u16::from_le_bytes([body[6], body[7]]) == 24 =>
            {
                let mut mtime = [0u8; 8];
                mtime.copy_from_slice(&body[8..16]);
                ntfs = filetime_to_system_time(u64::from_le_bytes(mtime));
            }
            _ => {}
        }
        cursor = start + len;
    }
    extended.or(ntfs)
}

/// A Windows FILETIME (100 ns steps since 1601-01-01 UTC). `None` for 0
/// and for times before 1970.
fn filetime_to_system_time(filetime: u64) -> Option<SystemTime> {
    if filetime == 0 {
        return None;
    }
    let secs = (filetime / 10_000_000).checked_sub(FILETIME_UNIX_OFFSET_SECS)?;
    let nanos = (filetime % 10_000_000) as u32 * 100;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

fn from_unix_secs(secs: i64) -> Option<SystemTime> {
    if secs >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(secs.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SystemTime {
        let wall = NaiveDate::from_ymd_opt(y, mo, d)
            .unwrap()
            .and_hms_opt(h, mi, s)
            .unwrap();
        local_to_system_time(wall).unwrap()
    }

    fn dos(y: u16, mo: u16, d: u16, h: u16, mi: u16, s: u16) -> (u16, u16) {
        (
            ((y - 1980) << 9) | (mo << 5) | d,
            (h << 11) | (mi << 5) | (s / 2),
        )
    }

    #[test]
    fn dos_fields_are_local_wall_clock() {
        // 1990-06-15 12:30:00 on this machine's clock, whatever its zone.
        let (date, time) = dos(1990, 6, 15, 12, 30, 0);
        assert_eq!(
            dos_to_system_time(date, time),
            Some(local(1990, 6, 15, 12, 30, 0))
        );
        let (date, time) = dos(2026, 12, 14, 18, 39, 58);
        assert_eq!(
            dos_to_system_time(date, time),
            Some(local(2026, 12, 14, 18, 39, 58))
        );
    }

    #[test]
    fn zero_and_impossible_dos_fields_have_no_time() {
        assert_eq!(dos_to_system_time(0, 0), None);
        let (date, _) = dos(2026, 2, 30, 0, 0, 0); // 30 February
        assert_eq!(dos_to_system_time(date, 0), None);
        let (date, _) = dos(2026, 1, 1, 0, 0, 0);
        assert_eq!(dos_to_system_time(date, 24 << 11), None); // hour 24
    }

    #[test]
    fn writing_then_reading_keeps_the_time_to_two_seconds() {
        for (y, mo, d, h, mi, s) in [
            (1990u16, 6u16, 15u16, 12u16, 30u16, 0u16),
            (2026, 12, 14, 23, 59, 58),
            (2026, 3, 4, 10, 30, 1),
        ] {
            let [month, day, hour, minute, second] = [mo, d, h, mi, s].map(u32::from);
            let t = local(i32::from(y), month, day, hour, minute, second);
            let (time, date) = system_time_to_dos(t);
            assert_eq!((date, time), dos(y, mo, d, h, mi, s));
            let back = dos_to_system_time(date, time).unwrap();
            let gap = t.duration_since(back).unwrap();
            assert!(
                gap < Duration::from_secs(2),
                "{y}-{mo}-{d} {h}:{mi}:{s} came back {gap:?} early"
            );
        }
    }

    #[test]
    fn times_outside_the_dos_range_are_clamped() {
        assert_eq!(
            system_time_to_dos(UNIX_EPOCH),
            (0, dos(1980, 1, 1, 0, 0, 0).0)
        );
        let far = local(2107, 12, 31, 23, 59, 58) + Duration::from_secs(86_400 * 400);
        let (time, date) = system_time_to_dos(far);
        assert_eq!((date, time), dos(2107, 12, 31, 23, 59, 58));
    }

    #[test]
    fn zip_datetime_matches_the_dos_fields() {
        let t = local(2026, 3, 4, 10, 30, 0);
        let dt = system_time_to_zip_datetime(t);
        assert_eq!(
            (
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second()
            ),
            (2026, 3, 4, 10, 30, 0)
        );
    }

    #[test]
    fn extra_fields_give_the_utc_instant() {
        // Info-ZIP central-directory form: flags 0b11 (mtime, atime), mtime only.
        let mut extended = vec![0x55, 0x54, 5, 0, 0b11];
        extended.extend_from_slice(&1_773_000_000u32.to_le_bytes());
        assert_eq!(
            extra_field_mtime(&extended),
            Some(UNIX_EPOCH + Duration::from_secs(1_773_000_000))
        );

        // NTFS: 2026-03-08 20:00:00 UTC = 1_773_000_000 Unix seconds.
        let filetime = (1_773_000_000u64 + FILETIME_UNIX_OFFSET_SECS) * 10_000_000;
        let mut ntfs = vec![0x0a, 0x00, 32, 0, 0, 0, 0, 0, 1, 0, 24, 0];
        ntfs.extend_from_slice(&filetime.to_le_bytes());
        ntfs.extend_from_slice(&[0u8; 16]);
        assert_eq!(
            extra_field_mtime(&ntfs),
            Some(UNIX_EPOCH + Duration::from_secs(1_773_000_000))
        );

        // Extended timestamp wins over NTFS, in either order; others are skipped.
        let mut both = vec![0x01, 0x00, 0, 0];
        both.extend_from_slice(&ntfs);
        let mut other = vec![0x55, 0x54, 5, 0, 1];
        other.extend_from_slice(&1_000_000_000u32.to_le_bytes());
        both.extend_from_slice(&other);
        assert_eq!(
            extra_field_mtime(&both),
            Some(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        );

        assert_eq!(extra_field_mtime(&[]), None);
        assert_eq!(extra_field_mtime(&[0x55, 0x54, 9, 0, 1, 2]), None); // runs past the end
    }
}
