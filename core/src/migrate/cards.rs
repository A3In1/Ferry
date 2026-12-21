//! P12.2: contacts as vCard 3.0 and calendars as iCalendar, written by the old phone and read by
//! the new one, so both apps only map to and from their own stores (ContactsContract and
//! CalendarContract, Contacts and EventKit). Only what both systems keep is carried: names,
//! phone numbers, email addresses, organisation, notes, birthdays; event title, times, all-day,
//! place, notes and a simple yearly/monthly/weekly/daily repeat.

/// One contact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contact {
    pub given: String,
    pub family: String,
    /// The display name ("FN"); built from the parts when empty.
    pub full: String,
    /// (label, number): label is "mobile", "home", "work" or "other".
    pub phones: Vec<(String, String)>,
    pub emails: Vec<(String, String)>,
    pub org: String,
    pub note: String,
    /// YYYY-MM-DD, or --MM-DD without a year.
    pub birthday: String,
}

/// One calendar event. Times are ms since 1970 (UTC); all-day events use midnight UTC of their
/// first day and of the day after their last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CalEvent {
    pub uid: String,
    pub title: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub all_day: bool,
    pub location: String,
    pub notes: String,
    /// "", "DAILY", "WEEKLY", "MONTHLY" or "YEARLY".
    pub repeat: String,
    /// The calendar it was in on the old phone.
    pub calendar: String,
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "")
        .replace(',', "\\,")
        .replace(';', "\\;")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits on unescaped `sep`.
fn split_unescaped(s: &str, sep: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut esc = false;
    for c in s.chars() {
        if esc {
            parts.last_mut().unwrap().push('\\');
            parts.last_mut().unwrap().push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == sep {
            parts.push(String::new());
        } else {
            parts.last_mut().unwrap().push(c);
        }
    }
    parts.iter().map(|p| unescape(p)).collect()
}

/// Folds lines longer than 75 bytes (RFC 6350 and 5545), on character boundaries.
fn fold(line: &str, out: &mut String) {
    let mut n = 0;
    for c in line.chars() {
        if n + c.len_utf8() > 75 {
            out.push_str("\r\n ");
            n = 1;
        }
        out.push(c);
        n += c.len_utf8();
    }
    out.push_str("\r\n");
}

/// Unfolded content lines as (name, params, value), names upper-case.
fn lines(text: &str) -> Vec<(String, Vec<String>, String)> {
    let mut unfolded: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = unfolded.last_mut()
        {
            last.push_str(rest);
        } else if !raw.is_empty() {
            unfolded.push(raw.to_string());
        }
    }
    unfolded
        .into_iter()
        .filter_map(|l| {
            let (head, value) = l.split_once(':')?;
            let mut parts = head.split(';');
            let name = parts.next()?.to_ascii_uppercase();
            // "item1.TEL" (Apple's grouping)
            let name = name.rsplit('.').next().unwrap_or(&name).to_string();
            let params = parts.map(|p| p.to_ascii_uppercase()).collect();
            Some((name, params, value.to_string()))
        })
        .collect()
}

fn label(params: &[String]) -> String {
    let all = params.join(";");
    for l in ["CELL", "MOBILE"] {
        if all.contains(l) {
            return "mobile".into();
        }
    }
    for (k, v) in [("HOME", "home"), ("WORK", "work")] {
        if all.contains(k) {
            return v.into();
        }
    }
    "other".into()
}

fn vcard_type(label: &str, phone: bool) -> &'static str {
    match (label, phone) {
        ("mobile", true) => "CELL",
        ("home", _) => "HOME",
        ("work", _) => "WORK",
        _ => {
            if phone {
                "VOICE"
            } else {
                "INTERNET"
            }
        }
    }
}

pub fn write_vcards(contacts: &[Contact]) -> String {
    let mut out = String::new();
    for c in contacts {
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        let full = if c.full.is_empty() {
            format!("{} {}", c.given, c.family).trim().to_string()
        } else {
            c.full.clone()
        };
        fold(
            &format!("N:{};{};;;", escape(&c.family), escape(&c.given)),
            &mut out,
        );
        fold(&format!("FN:{}", escape(&full)), &mut out);
        for (l, n) in &c.phones {
            fold(
                &format!("TEL;TYPE={}:{}", vcard_type(l, true), escape(n)),
                &mut out,
            );
        }
        for (l, e) in &c.emails {
            fold(
                &format!("EMAIL;TYPE={}:{}", vcard_type(l, false), escape(e)),
                &mut out,
            );
        }
        if !c.org.is_empty() {
            fold(&format!("ORG:{}", escape(&c.org)), &mut out);
        }
        if !c.note.is_empty() {
            fold(&format!("NOTE:{}", escape(&c.note)), &mut out);
        }
        if !c.birthday.is_empty() {
            fold(&format!("BDAY:{}", c.birthday), &mut out);
        }
        out.push_str("END:VCARD\r\n");
    }
    out
}

pub fn read_vcards(text: &str) -> Vec<Contact> {
    let mut out = Vec::new();
    let mut cur: Option<Contact> = None;
    for (name, params, value) in lines(text) {
        match name.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VCARD") => cur = Some(Contact::default()),
            "END" if value.eq_ignore_ascii_case("VCARD") => {
                if let Some(mut c) = cur.take() {
                    if c.full.is_empty() {
                        c.full = format!("{} {}", c.given, c.family).trim().to_string();
                    }
                    out.push(c);
                }
            }
            _ => {
                let Some(c) = cur.as_mut() else { continue };
                match name.as_str() {
                    "N" => {
                        let p = split_unescaped(&value, ';');
                        c.family = p.first().cloned().unwrap_or_default();
                        c.given = p.get(1).cloned().unwrap_or_default();
                    }
                    "FN" => c.full = unescape(&value),
                    "TEL" => c.phones.push((label(&params), unescape(&value))),
                    "EMAIL" => c.emails.push((label(&params), unescape(&value))),
                    "ORG" => {
                        c.org = split_unescaped(&value, ';')
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                    "NOTE" => c.note = unescape(&value),
                    "BDAY" => c.birthday = value.trim().to_string(),
                    _ => {}
                }
            }
        }
    }
    out
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const DAY_MS: i64 = 86_400_000;

fn fmt_date(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    format!("{y:04}{m:02}{d:02}")
}

fn fmt_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let t = secs.rem_euclid(86_400);
    format!(
        "{}T{:02}{:02}{:02}Z",
        fmt_date(ms),
        t / 3600,
        t / 60 % 60,
        t % 60
    )
}

/// `YYYYMMDD` or `YYYYMMDDTHHMMSS[Z]` as ms (a time without Z is read as UTC: the phones write Z).
fn parse_time(v: &str) -> Option<(i64, bool)> {
    let v = v.trim();
    let num = |a: usize, b: usize| v.get(a..b)?.parse::<i64>().ok();
    let day = days_from_civil(num(0, 4)?, num(4, 6)?, num(6, 8)?);
    if v.len() == 8 {
        return Some((day * DAY_MS, true));
    }
    if v.as_bytes().get(8) != Some(&b'T') {
        return None;
    }
    let secs = num(9, 11)? * 3600 + num(11, 13)? * 60 + num(13, 15)?;
    Some((day * DAY_MS + secs * 1000, false))
}

pub fn write_ics(events: &[CalEvent]) -> String {
    let mut out =
        String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Ferry//New phone//EN\r\n");
    for e in events {
        out.push_str("BEGIN:VEVENT\r\n");
        fold(&format!("UID:{}", escape(&e.uid)), &mut out);
        fold(&format!("DTSTAMP:{}", fmt_utc(e.start_ms)), &mut out);
        if e.all_day {
            fold(
                &format!("DTSTART;VALUE=DATE:{}", fmt_date(e.start_ms)),
                &mut out,
            );
            fold(
                &format!("DTEND;VALUE=DATE:{}", fmt_date(e.end_ms)),
                &mut out,
            );
        } else {
            fold(&format!("DTSTART:{}", fmt_utc(e.start_ms)), &mut out);
            fold(&format!("DTEND:{}", fmt_utc(e.end_ms)), &mut out);
        }
        fold(&format!("SUMMARY:{}", escape(&e.title)), &mut out);
        if !e.location.is_empty() {
            fold(&format!("LOCATION:{}", escape(&e.location)), &mut out);
        }
        if !e.notes.is_empty() {
            fold(&format!("DESCRIPTION:{}", escape(&e.notes)), &mut out);
        }
        if !e.repeat.is_empty() {
            fold(&format!("RRULE:FREQ={}", e.repeat), &mut out);
        }
        if !e.calendar.is_empty() {
            fold(&format!("CATEGORIES:{}", escape(&e.calendar)), &mut out);
        }
        out.push_str("END:VEVENT\r\n");
    }
    out.push_str("END:VCALENDAR\r\n");
    out
}

pub fn read_ics(text: &str) -> Vec<CalEvent> {
    let mut out = Vec::new();
    let mut cur: Option<CalEvent> = None;
    for (name, _params, value) in lines(text) {
        match name.as_str() {
            "BEGIN" if value.eq_ignore_ascii_case("VEVENT") => cur = Some(CalEvent::default()),
            "END" if value.eq_ignore_ascii_case("VEVENT") => {
                if let Some(mut e) = cur.take() {
                    if e.end_ms < e.start_ms {
                        e.end_ms = e.start_ms + if e.all_day { DAY_MS } else { 0 };
                    }
                    out.push(e);
                }
            }
            _ => {
                let Some(e) = cur.as_mut() else { continue };
                match name.as_str() {
                    "UID" => e.uid = unescape(&value),
                    "SUMMARY" => e.title = unescape(&value),
                    "LOCATION" => e.location = unescape(&value),
                    "DESCRIPTION" => e.notes = unescape(&value),
                    "CATEGORIES" => e.calendar = unescape(&value),
                    "DTSTART" => {
                        if let Some((ms, all_day)) = parse_time(&value) {
                            e.start_ms = ms;
                            e.all_day = all_day;
                        }
                    }
                    "DTEND" => {
                        if let Some((ms, _)) = parse_time(&value) {
                            e.end_ms = ms;
                        }
                    }
                    "RRULE" => {
                        e.repeat = value
                            .split(';')
                            .find_map(|p| p.strip_prefix("FREQ="))
                            .filter(|f| ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"].contains(f))
                            .unwrap_or_default()
                            .to_string()
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contacts_round_trip() {
        let cs = vec![
            Contact {
                given: "Ana".into(),
                family: "Lima; Costa".into(),
                full: "Ana Lima, Costa".into(),
                phones: vec![("mobile".into(), "+55 11 9999".into()), ("work".into(), "123".into())],
                emails: vec![("home".into(), "ana@example.com".into())],
                org: "Acme".into(),
                note: "Met at the fair\nline two, with a very long note that needs folding past seventy-five bytes ✓".into(),
                birthday: "1990-05-04".into(),
            },
            Contact {
                given: "Bo".into(),
                ..Default::default()
            },
        ];
        let text = write_vcards(&cs);
        assert!(text.lines().all(|l| l.len() <= 76));
        let back = read_vcards(&text);
        assert_eq!(back[0], cs[0]);
        assert_eq!(back[1].full, "Bo");
    }

    #[test]
    fn reads_an_iphone_export() {
        let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Doe;John;;;\r\nFN:John Doe\r\nitem1.TEL;type=pref:555\r\n\
                    TEL;type=CELL;type=VOICE:+1 555 0100\r\nEMAIL;type=INTERNET;type=WORK:j@w.com\r\nORG:Big Co;Sales\r\n\
                    BDAY;value=date:--05-04\r\nNOTE:fold\r\n ed\r\nEND:VCARD\r\n";
        let c = &read_vcards(text)[0];
        assert_eq!((c.given.as_str(), c.family.as_str()), ("John", "Doe"));
        assert_eq!(c.phones[1], ("mobile".into(), "+1 555 0100".into()));
        assert_eq!(c.emails[0].0, "work");
        assert_eq!(c.org, "Big Co, Sales");
        assert_eq!(c.birthday, "--05-04");
        assert_eq!(c.note, "folded");
    }

    #[test]
    fn events_round_trip_with_dates_intact() {
        let es = vec![
            CalEvent {
                uid: "a@1".into(),
                title: "Dentist, Dr. Ray".into(),
                start_ms: 1_700_000_000_000,
                end_ms: 1_700_003_600_000,
                location: "Main St; 2".into(),
                notes: "Bring the card".into(),
                repeat: "YEARLY".into(),
                calendar: "Home".into(),
                ..Default::default()
            },
            CalEvent {
                uid: "b".into(),
                title: "Holiday".into(),
                start_ms: days_from_civil(2024, 2, 29) * DAY_MS,
                end_ms: days_from_civil(2024, 3, 2) * DAY_MS,
                all_day: true,
                ..Default::default()
            },
        ];
        let text = write_ics(&es);
        assert!(text.contains("DTSTART;VALUE=DATE:20240229"));
        assert_eq!(read_ics(&text), es);
    }

    #[test]
    fn civil_dates_are_right() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(days_from_civil(2000, 2, 29)), (2000, 2, 29));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(fmt_utc(0), "19700101T000000Z");
        assert_eq!(
            parse_time("20231114T221320Z"),
            Some((1_700_000_000_000, false))
        );
    }
}
