//! The editable metadata fields, and turning what the user typed into validated edits.

/// Separator for the People field. Commas are allowed inside names ("Smith, John").
pub const PEOPLE_SEPARATOR: char = ';';

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Date,
    Time,
    Digitized,
    Offset,
    Latitude,
    Longitude,
    Altitude,
    Caption,
    Credit,
    City,
    State,
    Country,
    Sublocation,
    People,
}

pub const COUNT: usize = 14;

/// One string per [`Field`], indexed by `Field as usize`.
pub type Values = [String; COUNT];

impl Field {
    pub const ALL: [Field; COUNT] = [
        Field::Date,
        Field::Time,
        Field::Digitized,
        Field::Offset,
        Field::Latitude,
        Field::Longitude,
        Field::Altitude,
        Field::Caption,
        Field::Credit,
        Field::City,
        Field::State,
        Field::Country,
        Field::Sublocation,
        Field::People,
    ];

    pub fn idx(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Field::Date => "Original Date:",
            Field::Time => "Original Time:",
            Field::Digitized => "Digitized:",
            Field::Offset => "UTC Offset:",
            Field::Latitude => "Latitude:",
            Field::Longitude => "Longitude:",
            Field::Altitude => "Altitude:",
            Field::Caption => "Description:",
            Field::Credit => "Credit:",
            Field::City => "City:",
            Field::State => "State:",
            Field::Country => "Country:",
            Field::Sublocation => "Sub-Location:",
            Field::People => "People:",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Field::Date => "YYYY:MM:DD",
            Field::Time => "HH:MM:SS",
            Field::Digitized => "YYYY:MM:DD [HH:MM:SS]",
            Field::Offset => "-05:00",
            Field::Latitude => "Decimal, e.g. 40.7128",
            Field::Longitude => "Decimal, e.g. -74.0060",
            Field::Altitude => "Meters (negative = below sea level)",
            Field::Caption => "Caption",
            Field::Credit => "Photographer",
            Field::City => "City",
            Field::State => "State",
            Field::Country => "Country",
            Field::Sublocation => "Landmark / Venue",
            Field::People => "Semicolon-separated names",
        }
    }
}

/// What to do with one field across every selected file.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Keep,
    Set(String),
    Remove,
}

pub type Edits = [Action; COUNT];

/// Works out the edits from the form.
///
/// * `loaded`: the value shown when the selection was loaded (blank if the files differ)
/// * `typed`: what is in the box now
/// * `remove`: the ✕ button was pressed (needed to clear a field whose values differ)
///
/// A field left as loaded is kept; a field the user emptied is removed; anything else is set.
/// Every value is validated and normalized, so nothing is written if any field is invalid.
pub fn build_edits(
    loaded: &Values,
    typed: &Values,
    remove: &[bool; COUNT],
) -> Result<Edits, String> {
    let mut edits: Edits = std::array::from_fn(|_| Action::Keep);
    for f in Field::ALL {
        let i = f.idx();
        let v = typed[i].trim();
        edits[i] = if remove[i] {
            Action::Remove
        } else if v == loaded[i].trim() {
            Action::Keep
        } else if v.is_empty() {
            Action::Remove
        } else {
            let label = f.label().trim_end_matches(':');
            Action::Set(normalize(f, v).map_err(|e| format!("{label}: {e}"))?)
        };
    }
    Ok(edits)
}

fn normalize(f: Field, v: &str) -> Result<String, String> {
    match f {
        Field::Date => normalize_date(v),
        Field::Time => normalize_time(v),
        Field::Digitized => normalize_datetime(v),
        Field::Offset => normalize_offset(v),
        Field::Latitude => parse_coord(v, 90.0).map(format_coord),
        Field::Longitude => parse_coord(v, 180.0).map(format_coord),
        Field::Altitude => parse_altitude(v).map(format_altitude),
        Field::People => {
            let people = split_people(v);
            if people.is_empty() {
                Err("enter at least one name".into())
            } else {
                Ok(people.join("; "))
            }
        }
        _ => Ok(v.to_string()),
    }
}

fn numbers(s: &str, seps: &[char], count: usize) -> Option<Vec<u32>> {
    let parts: Vec<&str> = s.split(seps).collect();
    if parts.len() != count
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    parts.iter().map(|p| p.parse().ok()).collect()
}

/// `YYYY:MM:DD` (also accepts `-` or `/` separators) → `YYYY:MM:DD`.
pub fn normalize_date(s: &str) -> Result<String, String> {
    let err = || format!("\"{s}\" isn't a date like 1950:06:21");
    let n = numbers(s, &[':', '-', '/'], 3).ok_or_else(err)?;
    let (y, m, d) = (n[0], n[1], n[2]);
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(err());
    }
    Ok(format!("{y:04}:{m:02}:{d:02}"))
}

/// `HH:MM` or `HH:MM:SS` → `HH:MM:SS`.
pub fn normalize_time(s: &str) -> Result<String, String> {
    let err = || format!("\"{s}\" isn't a time like 14:30 or 14:30:00");
    let n = numbers(s, &[':'], 3)
        .or_else(|| {
            numbers(s, &[':'], 2).map(|mut v| {
                v.push(0);
                v
            })
        })
        .ok_or_else(err)?;
    if n[0] > 23 || n[1] > 59 || n[2] > 59 {
        return Err(err());
    }
    Ok(format!("{:02}:{:02}:{:02}", n[0], n[1], n[2]))
}

/// `date` or `date time` → `YYYY:MM:DD HH:MM:SS` (EXIF needs both; a missing time is 00:00:00).
pub fn normalize_datetime(s: &str) -> Result<String, String> {
    let mut parts = s.split_whitespace();
    let date = normalize_date(parts.next().unwrap_or(""))?;
    let time = match parts.next() {
        Some(t) => normalize_time(t)?,
        None => "00:00:00".to_string(),
    };
    if parts.next().is_some() {
        return Err(format!("\"{s}\" isn't a date like 1950:06:21 14:30:00"));
    }
    Ok(format!("{date} {time}"))
}

/// `±HH:MM` → `±HH:MM`.
pub fn normalize_offset(s: &str) -> Result<String, String> {
    let err = || format!("\"{s}\" isn't an offset like -05:00 or +01:00");
    let (sign, rest) = match s.chars().next() {
        Some(c @ ('+' | '-')) => (c, &s[1..]),
        _ => return Err(err()),
    };
    let n = numbers(rest, &[':'], 2).ok_or_else(err)?;
    if n[0] > 14 || n[1] > 59 {
        return Err(err());
    }
    Ok(format!("{sign}{:02}:{:02}", n[0], n[1]))
}

pub fn parse_coord(s: &str, max: f64) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(x) if x.is_finite() && x.abs() <= max => Ok(x),
        Ok(_) => Err(format!("must be between -{max} and {max}")),
        Err(_) => Err(format!("\"{s}\" isn't a decimal number like 40.7128")),
    }
}

pub fn format_coord(x: f64) -> String {
    format!("{x:.6}")
}

pub fn parse_altitude(s: &str) -> Result<f64, String> {
    match s.parse::<f64>() {
        Ok(x) if x.is_finite() && x.abs() < 1e7 => Ok(x),
        _ => Err(format!("\"{s}\" isn't a number of meters")),
    }
}

/// Altitude rounded to centimeters, without trailing zeros (12.7, -3, 1500.25).
pub fn format_altitude(x: f64) -> String {
    let r = (x * 100.0).round() / 100.0;
    if r == 0.0 { "0".into() } else { format!("{r}") }
}

pub fn split_people(s: &str) -> Vec<String> {
    s.split(PEOPLE_SEPARATOR)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

/// Decimal degrees → [degrees/1, minutes/1, hundredths-of-seconds/100].
/// Works in whole hundredths so seconds can never round up to 60.
pub fn decimal_to_dms(decimal: f64) -> [(u32, u32); 3] {
    let total = (decimal.abs() * 360_000.0).round() as u64;
    let deg = total / 360_000;
    let min = (total % 360_000) / 6_000;
    let sec = total % 6_000;
    [(deg as u32, 1), (min as u32, 1), (sec as u32, 100)]
}

/// [degrees, minutes, seconds] rationals → decimal degrees. `None` on a zero denominator.
pub fn dms_to_decimal(parts: &[(u32, u32)]) -> Option<f64> {
    if parts.len() < 3 {
        return None;
    }
    let mut total = 0.0;
    for (&(n, d), scale) in parts.iter().zip([1.0, 60.0, 3600.0]) {
        if d == 0 {
            return None;
        }
        total += n as f64 / d as f64 / scale;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times() {
        assert_eq!(normalize_date("1950-6-21").unwrap(), "1950:06:21");
        assert!(normalize_date("1950:13:01").is_err());
        assert!(normalize_date("June 1950").is_err());
        assert_eq!(normalize_time("9:05").unwrap(), "09:05:00");
        assert!(normalize_time("24:00").is_err());
        assert_eq!(
            normalize_datetime("1950:06:21").unwrap(),
            "1950:06:21 00:00:00"
        );
        assert_eq!(
            normalize_datetime("1950:06:21 14:30").unwrap(),
            "1950:06:21 14:30:00"
        );
        assert_eq!(normalize_offset("-5:00").unwrap(), "-05:00");
        assert!(normalize_offset("05:00").is_err());
    }

    #[test]
    fn coords_and_altitude() {
        assert!(parse_coord("91", 90.0).is_err());
        assert!(parse_coord("40°N", 90.0).is_err());
        assert_eq!(format_altitude(parse_altitude("-12.70").unwrap()), "-12.7");
        assert_eq!(format_altitude(1500.0), "1500");
    }

    #[test]
    fn dms_never_rounds_to_sixty_seconds() {
        let dms = decimal_to_dms(10.999_999_999);
        assert_eq!(dms, [(11, 1), (0, 1), (0, 100)]);
        let back = dms_to_decimal(&decimal_to_dms(40.712_776)).unwrap();
        assert!((back - 40.712_776).abs() < 1e-6);
        assert_eq!(dms_to_decimal(&[(1, 0), (0, 1), (0, 1)]), None);
    }

    #[test]
    fn people_allow_commas() {
        assert_eq!(
            split_people("Smith, John; Doe, Jane ;"),
            ["Smith, John", "Doe, Jane"]
        );
    }

    #[test]
    fn edits_keep_set_remove() {
        let mut loaded: Values = Default::default();
        loaded[Field::City.idx()] = "Boston".into();
        loaded[Field::Altitude.idx()] = "12.7".into();
        let mut typed = loaded.clone();
        typed[Field::City.idx()] = String::new(); // erased → remove
        typed[Field::Date.idx()] = "1950-06-21".into(); // new → set (normalized)
        let mut remove = [false; COUNT];
        remove[Field::Credit.idx()] = true; // ✕ on a mixed field → remove
        let e = build_edits(&loaded, &typed, &remove).unwrap();
        assert_eq!(e[Field::City.idx()], Action::Remove);
        assert_eq!(e[Field::Date.idx()], Action::Set("1950:06:21".into()));
        assert_eq!(e[Field::Credit.idx()], Action::Remove);
        assert_eq!(e[Field::Altitude.idx()], Action::Keep); // untouched → not rewritten
        assert_eq!(e[Field::Caption.idx()], Action::Keep);

        typed[Field::Latitude.idx()] = "100".into();
        assert!(build_edits(&loaded, &typed, &remove).is_err());
    }
}
