//! Reading metadata from image files and writing edits back.

use crate::fields::{self, Action, Edits, Field, Values};
use crate::xmp;
use bytes::Bytes;
use img_parts::ImageEXIF;
use img_parts::jpeg::{Jpeg, JpegSegment};
use img_parts::png::{Png, PngChunk};
use little_exif::endian::Endian;
use little_exif::exif_tag::ExifTag;
use little_exif::exif_tag_format::ExifTagFormat;
use little_exif::filetype::FileExtension;
use little_exif::ifd::ExifTagGroup;
use little_exif::metadata::Metadata;
use little_exif::rational::uR64;
use std::fs;
use std::io::Write;
use std::path::Path;

const JPEG_XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";
/// TIFF tag holding the XMP packet. It belongs in IFD0.
const TIFF_XMP_TAG: u16 = 0x02BC;
/// Largest payload a JPEG segment can hold (65535 minus the 2-byte length).
const JPEG_SEGMENT_MAX: usize = 65533;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Jpeg,
    Png,
    Tiff,
}

impl Kind {
    pub fn from_path(path: &Path) -> Option<Kind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" => Some(Kind::Jpeg),
            "png" => Some(Kind::Png),
            "tif" | "tiff" => Some(Kind::Tiff),
            _ => None,
        }
    }

    fn little_exif(self) -> FileExtension {
        match self {
            Kind::Jpeg => FileExtension::JPEG,
            Kind::Png => FileExtension::PNG {
                as_zTXt_chunk: false,
            },
            Kind::Tiff => FileExtension::TIFF,
        }
    }
}

/// Image files to list: supported extensions, skipping hidden files and macOS `._` sidecars.
pub fn is_listed(path: &Path) -> bool {
    let hidden = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.starts_with('.'));
    !hidden && path.is_file() && Kind::from_path(path).is_some()
}

// ───────────────────────────── Reading ─────────────────────────────

fn tag(md: &Metadata, t: ExifTag) -> Option<&ExifTag> {
    md.get_tag(&t).next()
}

fn rationals(v: &[uR64]) -> Vec<(u32, u32)> {
    v.iter().map(|r| (r.nominator, r.denominator)).collect()
}

fn read_exif(md: &Metadata, out: &mut Values) {
    let mut set = |f: Field, v: String| out[f.idx()] = v.trim().to_string();

    if let Some(ExifTag::DateTimeOriginal(v)) = tag(md, ExifTag::DateTimeOriginal(String::new())) {
        let mut parts = v.split_whitespace();
        set(Field::Date, parts.next().unwrap_or("").to_string());
        set(Field::Time, parts.next().unwrap_or("").to_string());
    }
    if let Some(ExifTag::CreateDate(v)) = tag(md, ExifTag::CreateDate(String::new())) {
        set(Field::Digitized, v.clone());
    }
    if let Some(ExifTag::OffsetTimeOriginal(v)) =
        tag(md, ExifTag::OffsetTimeOriginal(String::new()))
    {
        set(Field::Offset, v.clone());
    }

    let coord = |value: Option<&ExifTag>, reference: Option<&ExifTag>, negative: &str| {
        let parts = match value {
            Some(ExifTag::GPSLatitude(v) | ExifTag::GPSLongitude(v)) => rationals(v),
            _ => return None,
        };
        let mut x = fields::dms_to_decimal(&parts)?;
        if let Some(ExifTag::GPSLatitudeRef(r) | ExifTag::GPSLongitudeRef(r)) = reference
            && r.trim() == negative
        {
            x = -x;
        }
        Some(fields::format_coord(x))
    };
    if let Some(v) = coord(
        tag(md, ExifTag::GPSLatitude(Vec::new())),
        tag(md, ExifTag::GPSLatitudeRef(String::new())),
        "S",
    ) {
        set(Field::Latitude, v);
    }
    if let Some(v) = coord(
        tag(md, ExifTag::GPSLongitude(Vec::new())),
        tag(md, ExifTag::GPSLongitudeRef(String::new())),
        "W",
    ) {
        set(Field::Longitude, v);
    }

    if let Some(ExifTag::GPSAltitude(v)) = tag(md, ExifTag::GPSAltitude(Vec::new()))
        && let Some(r) = v.first()
        && r.denominator != 0
    {
        let mut alt = r.nominator as f64 / r.denominator as f64;
        if let Some(ExifTag::GPSAltitudeRef(b)) = tag(md, ExifTag::GPSAltitudeRef(Vec::new()))
            && b.first() == Some(&1)
        {
            alt = -alt;
        }
        set(Field::Altitude, fields::format_altitude(alt));
    }

    if let Some(ExifTag::ImageDescription(v)) = tag(md, ExifTag::ImageDescription(String::new())) {
        set(Field::Caption, v.clone());
    }
    if let Some(ExifTag::Artist(v)) = tag(md, ExifTag::Artist(String::new())) {
        set(Field::Credit, v.clone());
    }
}

fn xmp_text(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| "XMP is not valid UTF-8".to_string())
}

fn jpeg_xmp_index(jpeg: &Jpeg) -> Option<usize> {
    jpeg.segments()
        .iter()
        .position(|s| s.marker() == 0xE1 && s.contents().starts_with(JPEG_XMP_HEADER))
}

fn jpeg_xmp(jpeg: &Jpeg) -> Result<Option<String>, String> {
    jpeg_xmp_index(jpeg)
        .map(|i| xmp_text(&jpeg.segments()[i].contents()[JPEG_XMP_HEADER.len()..]))
        .transpose()
}

/// Index of the XMP iTXt chunk and, if it can be read, its text.
fn png_xmp_chunk(png: &Png) -> Option<(usize, Result<String, String>)> {
    png.chunks().iter().enumerate().find_map(|(i, c)| {
        if c.kind() != *b"iTXt" {
            return None;
        }
        let data = c.contents();
        let rest = data.strip_prefix(PNG_XMP_KEYWORD)?.strip_prefix(b"\0")?;
        // compression flag, compression method, language tag\0, translated keyword\0, text
        let parsed = (|| {
            let (&compressed, rest) = rest.split_first()?;
            let rest = rest.get(1..)?;
            let lang_end = rest.iter().position(|&b| b == 0)?;
            let rest = &rest[lang_end + 1..];
            let kw_end = rest.iter().position(|&b| b == 0)?;
            Some((compressed, &rest[kw_end + 1..]))
        })();
        Some((
            i,
            match parsed {
                None => Err("PNG XMP chunk is malformed".into()),
                Some((0, text)) => xmp_text(text),
                Some(_) => Err("compressed PNG XMP is not supported".into()),
            },
        ))
    })
}

fn tiff_xmp(md: &Metadata) -> Result<Option<String>, String> {
    // Older versions of this app put it in the EXIF IFD, so look there too.
    for group in [ExifTagGroup::GENERIC, ExifTagGroup::EXIF] {
        if let Some(t) = md.get_tag_by_hex(TIFF_XMP_TAG, Some(group)).next() {
            return match t {
                ExifTag::UnknownINT8U(b, ..) | ExifTag::UnknownUNDEF(b, ..) => {
                    xmp_text(b).map(Some)
                }
                ExifTag::UnknownSTRING(s, ..) => Ok(Some(s.clone())),
                _ => Err("TIFF XMP tag has an unexpected type".into()),
            };
        }
    }
    Ok(None)
}

/// Reads all fields from one file (a single read of the file).
pub fn read_file(path: &Path) -> Result<Values, String> {
    let kind = Kind::from_path(path).ok_or("unsupported file type")?;
    let buf = fs::read(path).map_err(|e| e.to_string())?;
    let mut values: Values = Default::default();

    let md = Metadata::new_from_vec(&buf, kind.little_exif()).ok();
    if let Some(md) = &md {
        read_exif(md, &mut values);
    }

    let packet = match kind {
        Kind::Tiff => md.as_ref().map_or(Ok(None), tiff_xmp)?,
        Kind::Jpeg => jpeg_xmp(&Jpeg::from_bytes(Bytes::from(buf)).map_err(|e| e.to_string())?)?,
        Kind::Png => {
            let png = Png::from_bytes(Bytes::from(buf)).map_err(|e| e.to_string())?;
            png_xmp_chunk(&png).map(|(_, x)| x).transpose()?
        }
    };
    if let Some(packet) = packet {
        for (p, v) in xmp::PROPS.iter().zip(xmp::read(&packet)?) {
            values[p.field.idx()] = v;
        }
    }
    Ok(values)
}

// ───────────────────────────── Writing ─────────────────────────────

fn resolve(action: &Action, current: &str) -> String {
    match action {
        Action::Keep => current.to_string(),
        Action::Set(v) => v.clone(),
        Action::Remove => String::new(),
    }
}

/// Applies the EXIF edits to `md`. Returns whether anything changed.
fn apply_exif(md: &mut Metadata, current: &Values, edits: &Edits) -> Result<bool, String> {
    let e = |f: Field| &edits[f.idx()];
    let mut changed = false;

    if *e(Field::Date) != Action::Keep || *e(Field::Time) != Action::Keep {
        let date = resolve(e(Field::Date), &current[Field::Date.idx()]);
        let time = resolve(e(Field::Time), &current[Field::Time.idx()]);
        if date.is_empty() && time.is_empty() {
            md.remove_tag(ExifTag::DateTimeOriginal(String::new()));
        } else if date.is_empty() {
            return Err("has no original date, so a time can't be set on its own".into());
        } else {
            let time = if time.is_empty() {
                "00:00:00".into()
            } else {
                time
            };
            md.set_tag(ExifTag::DateTimeOriginal(format!("{date} {time}")));
        }
        changed = true;
    }

    let mut string_tag = |f: Field, make: fn(String) -> ExifTag| match e(f) {
        Action::Keep => {}
        Action::Set(v) => {
            md.set_tag(make(v.clone()));
            changed = true;
        }
        Action::Remove => {
            md.remove_tag(make(String::new()));
            changed = true;
        }
    };
    string_tag(Field::Digitized, ExifTag::CreateDate);
    string_tag(Field::Offset, ExifTag::OffsetTimeOriginal);
    string_tag(Field::Caption, ExifTag::ImageDescription);
    string_tag(Field::Credit, ExifTag::Artist);

    let dms = |x: f64| {
        fields::decimal_to_dms(x)
            .into_iter()
            .map(|(nominator, denominator)| uR64 {
                nominator,
                denominator,
            })
            .collect::<Vec<_>>()
    };
    match e(Field::Latitude) {
        Action::Keep => {}
        Action::Set(v) => {
            let x = fields::parse_coord(v, 90.0)?;
            md.set_tag(ExifTag::GPSLatitude(dms(x)));
            md.set_tag(ExifTag::GPSLatitudeRef(
                if x < 0.0 { "S" } else { "N" }.into(),
            ));
            changed = true;
        }
        Action::Remove => {
            md.remove_tag(ExifTag::GPSLatitude(Vec::new()));
            md.remove_tag(ExifTag::GPSLatitudeRef(String::new()));
            changed = true;
        }
    }
    match e(Field::Longitude) {
        Action::Keep => {}
        Action::Set(v) => {
            let x = fields::parse_coord(v, 180.0)?;
            md.set_tag(ExifTag::GPSLongitude(dms(x)));
            md.set_tag(ExifTag::GPSLongitudeRef(
                if x < 0.0 { "W" } else { "E" }.into(),
            ));
            changed = true;
        }
        Action::Remove => {
            md.remove_tag(ExifTag::GPSLongitude(Vec::new()));
            md.remove_tag(ExifTag::GPSLongitudeRef(String::new()));
            changed = true;
        }
    }
    match e(Field::Altitude) {
        Action::Keep => {}
        Action::Set(v) => {
            let x = fields::parse_altitude(v)?;
            let cm = (x.abs() * 100.0).round() as u32;
            md.set_tag(ExifTag::GPSAltitude(vec![uR64 {
                nominator: cm,
                denominator: 100,
            }]));
            md.set_tag(ExifTag::GPSAltitudeRef(vec![u8::from(x < 0.0)]));
            changed = true;
        }
        Action::Remove => {
            md.remove_tag(ExifTag::GPSAltitude(Vec::new()));
            md.remove_tag(ExifTag::GPSAltitudeRef(Vec::new()));
            changed = true;
        }
    }

    Ok(changed)
}

fn xmp_updates(edits: &Edits) -> xmp::Updates {
    std::array::from_fn(|i| {
        let p = &xmp::PROPS[i];
        match &edits[p.field.idx()] {
            Action::Keep => None,
            Action::Remove => Some(Vec::new()),
            Action::Set(v) if p.bag => Some(fields::split_people(v)),
            Action::Set(v) => Some(vec![v.clone()]),
        }
    })
}

/// Whether the file already carries EXIF, judged without parsing it.
fn has_exif(kind: Kind, buf: &[u8]) -> bool {
    let bytes = || Bytes::copy_from_slice(buf);
    match kind {
        Kind::Jpeg => Jpeg::from_bytes(bytes()).is_ok_and(|j| j.exif().is_some()),
        Kind::Png => Png::from_bytes(bytes()).is_ok_and(|p| p.exif().is_some()),
        Kind::Tiff => true,
    }
}

fn set_jpeg_xmp(buf: Vec<u8>, updates: &xmp::Updates) -> Result<Vec<u8>, String> {
    let mut jpeg = Jpeg::from_bytes(Bytes::from(buf)).map_err(|e| e.to_string())?;
    let current = jpeg_xmp(&jpeg)?;
    let merged = xmp::merge(current.as_deref().unwrap_or(xmp::EMPTY_PACKET), updates)?;

    let mut payload = JPEG_XMP_HEADER.to_vec();
    payload.extend_from_slice(merged.as_bytes());
    if payload.len() > JPEG_SEGMENT_MAX {
        return Err("XMP is too large for a JPEG segment (extended XMP isn't supported)".into());
    }
    let segment = JpegSegment::new_with_contents(0xE1, Bytes::from(payload));
    match jpeg_xmp_index(&jpeg) {
        Some(i) => jpeg.segments_mut()[i] = segment,
        None => {
            // After the JFIF/EXIF headers, where readers expect it.
            let at = jpeg
                .segments()
                .iter()
                .take_while(|s| matches!(s.marker(), 0xE0 | 0xE1))
                .count();
            jpeg.segments_mut().insert(at, segment);
        }
    }
    let mut out = Vec::new();
    jpeg.encoder()
        .write_to(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn set_png_xmp(buf: Vec<u8>, updates: &xmp::Updates) -> Result<Vec<u8>, String> {
    let mut png = Png::from_bytes(Bytes::from(buf)).map_err(|e| e.to_string())?;
    let existing = png_xmp_chunk(&png);
    let current = existing.as_ref().map(|(_, x)| x.clone()).transpose()?;
    let merged = xmp::merge(current.as_deref().unwrap_or(xmp::EMPTY_PACKET), updates)?;

    let mut payload = PNG_XMP_KEYWORD.to_vec();
    payload.extend_from_slice(&[0, 0, 0, 0, 0]); // keyword end, uncompressed, method, no language, no translation
    payload.extend_from_slice(merged.as_bytes());
    let chunk = PngChunk::new(*b"iTXt", Bytes::from(payload));
    match existing {
        Some((i, _)) => png.chunks_mut()[i] = chunk,
        None => {
            let at = png
                .chunks()
                .iter()
                .position(|c| c.kind() == *b"IDAT")
                .unwrap_or(png.chunks().len());
            png.chunks_mut().insert(at, chunk);
        }
    }
    let mut out = Vec::new();
    png.encoder()
        .write_to(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Writes `data` next to `path` and renames it into place, so a crash or full disk
/// can never leave a half-written photo behind.
fn atomic_write(path: &Path, data: &[u8]) -> Result<(), String> {
    let name = path.file_name().ok_or("no file name")?.to_string_lossy();
    let tmp = path.with_file_name(format!(".{name}.batch-exif.tmp"));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        if let Ok(meta) = fs::metadata(path) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| format!("couldn't save: {e}"))
}

/// Applies `edits` to one file. Returns `Ok(false)` if nothing needed changing.
pub fn write_file(path: &Path, edits: &Edits) -> Result<bool, String> {
    let kind = Kind::from_path(path).ok_or("unsupported file type")?;
    let mut buf = fs::read(path).map_err(|e| e.to_string())?;

    let mut md = match Metadata::new_from_vec(&buf, kind.little_exif()) {
        Ok(md) => md,
        // Starting from empty would wipe EXIF we merely failed to parse.
        Err(e) if has_exif(kind, &buf) => return Err(format!("couldn't read existing EXIF ({e})")),
        Err(_) => Metadata::new(),
    };
    let mut current: Values = Default::default();
    read_exif(&md, &mut current);

    let exif_changed = apply_exif(&mut md, &current, edits)?;
    let updates = xmp_updates(edits);
    let xmp_changed = updates.iter().any(Option::is_some);
    if !exif_changed && !xmp_changed {
        return Ok(false);
    }

    let io = |e: std::io::Error| format!("couldn't write EXIF ({e})");
    match kind {
        Kind::Tiff => {
            if xmp_changed {
                let merged = xmp::merge(
                    tiff_xmp(&md)?.as_deref().unwrap_or(xmp::EMPTY_PACKET),
                    &updates,
                )?;
                md.remove_tag_by_hex_group(TIFF_XMP_TAG, ExifTagGroup::EXIF);
                md.remove_tag_by_hex_group(TIFF_XMP_TAG, ExifTagGroup::GENERIC);
                let t = ExifTag::from_u16_with_data(
                    TIFF_XMP_TAG,
                    &ExifTagFormat::INT8U,
                    &merged.into_bytes(),
                    &Endian::Little,
                    &ExifTagGroup::GENERIC,
                )
                .map_err(|e| format!("couldn't build TIFF XMP tag ({e})"))?;
                md.set_tag(t);
            }
            // little_exif's TIFF writer needs the (baseline-required) resolution tags.
            // Add the standard 72 dpi defaults only where they're missing.
            let dpi72 = || {
                vec![uR64 {
                    nominator: 72,
                    denominator: 1,
                }]
            };
            if tag(&md, ExifTag::XResolution(Vec::new())).is_none() {
                md.set_tag(ExifTag::XResolution(dpi72()));
            }
            if tag(&md, ExifTag::YResolution(Vec::new())).is_none() {
                md.set_tag(ExifTag::YResolution(dpi72()));
            }
            if tag(&md, ExifTag::ResolutionUnit(Vec::new())).is_none() {
                md.set_tag(ExifTag::ResolutionUnit(vec![2]));
            }
            md.write_to_vec(&mut buf, kind.little_exif()).map_err(io)?;
        }
        Kind::Jpeg | Kind::Png => {
            if exif_changed {
                md.write_to_vec(&mut buf, kind.little_exif()).map_err(io)?;
            }
            // Read XMP after the EXIF write, which may itself touch the XMP (PNG).
            if xmp_changed {
                buf = if kind == Kind::Jpeg {
                    set_jpeg_xmp(buf, &updates)?
                } else {
                    set_png_xmp(buf, &updates)?
                };
            }
        }
    }

    atomic_write(path, &buf)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const FOREIGN_XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;

    /// Copies a fixture into a fresh temp dir and returns its path.
    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "batch-exif-test-{}-{name}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/testdata")
                .join(name),
            &path,
        )
        .unwrap();
        path
    }

    fn edits(pairs: &[(Field, Action)]) -> Edits {
        let mut e: Edits = std::array::from_fn(|_| Action::Keep);
        for (f, a) in pairs {
            e[f.idx()] = a.clone();
        }
        e
    }

    fn set(f: Field, v: &str) -> (Field, Action) {
        (f, Action::Set(v.into()))
    }

    fn round_trip(name: &str) {
        let path = fixture(name);
        let first = edits(&[
            set(Field::Date, "1950:06:21"),
            set(Field::Digitized, "2024:01:02 03:04:05"),
            set(Field::Latitude, "-33.868800"),
            set(Field::Longitude, "151.209300"),
            set(Field::Altitude, "-12.7"),
            set(Field::Caption, "Smith & Jones <wedding>"),
            set(Field::City, "Salem & Peabody"),
            set(Field::People, "Smith, John; Doe, Jane"),
        ]);
        assert_eq!(write_file(&path, &first), Ok(true), "{name}");
        let v = read_file(&path).unwrap();
        assert_eq!(v[Field::Date.idx()], "1950:06:21", "{name}");
        assert_eq!(v[Field::Time.idx()], "00:00:00", "{name}");
        assert_eq!(v[Field::Digitized.idx()], "2024:01:02 03:04:05", "{name}");
        assert_eq!(v[Field::Latitude.idx()], "-33.868800", "{name}");
        assert_eq!(v[Field::Longitude.idx()], "151.209300", "{name}");
        assert_eq!(v[Field::Altitude.idx()], "-12.7", "{name}");
        assert_eq!(v[Field::Caption.idx()], "Smith & Jones <wedding>", "{name}");
        assert_eq!(v[Field::City.idx()], "Salem & Peabody", "{name}");
        assert_eq!(v[Field::People.idx()], "Smith, John; Doe, Jane", "{name}");

        // A second edit touches only what it names.
        let second = edits(&[
            set(Field::Time, "14:30:00"),
            (Field::City, Action::Remove),
            (Field::Altitude, Action::Remove),
            set(Field::Country, "USA"),
        ]);
        assert_eq!(write_file(&path, &second), Ok(true), "{name}");
        let v = read_file(&path).unwrap();
        assert_eq!(v[Field::Date.idx()], "1950:06:21", "{name}");
        assert_eq!(v[Field::Time.idx()], "14:30:00", "{name}");
        assert_eq!(v[Field::City.idx()], "", "{name}");
        assert_eq!(v[Field::Altitude.idx()], "", "{name}");
        assert_eq!(v[Field::Country.idx()], "USA", "{name}");
        assert_eq!(v[Field::People.idx()], "Smith, John; Doe, Jane", "{name}");
        assert_eq!(v[Field::Latitude.idx()], "-33.868800", "{name}");

        assert_eq!(write_file(&path, &edits(&[])), Ok(false), "{name}");
        assert!(imagesize::size(&path).is_ok(), "{name} still a valid image");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn jpeg_round_trip() {
        round_trip("tiny.jpg");
    }

    #[test]
    fn png_round_trip() {
        round_trip("tiny.png");
    }

    #[test]
    fn tiff_round_trip() {
        round_trip("tiny.tif");
    }

    #[test]
    fn time_without_date_fails_and_leaves_file_alone() {
        let path = fixture("tiny.jpg");
        let before = fs::read(&path).unwrap();
        assert!(write_file(&path, &edits(&[set(Field::Time, "12:00:00")])).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn keeps_other_tools_xmp_in_jpeg() {
        let path = fixture("tiny.jpg");
        let mut jpeg = Jpeg::from_bytes(Bytes::from(fs::read(&path).unwrap())).unwrap();
        let mut payload = JPEG_XMP_HEADER.to_vec();
        payload.extend_from_slice(FOREIGN_XMP.as_bytes());
        jpeg.segments_mut().insert(
            1,
            JpegSegment::new_with_contents(0xE1, Bytes::from(payload)),
        );
        let mut buf = Vec::new();
        jpeg.encoder().write_to(&mut buf).unwrap();
        fs::write(&path, buf).unwrap();

        write_file(&path, &edits(&[set(Field::City, "Boston")])).unwrap();
        let jpeg = Jpeg::from_bytes(Bytes::from(fs::read(&path).unwrap())).unwrap();
        let packet = jpeg_xmp(&jpeg).unwrap().unwrap();
        assert!(packet.contains(r#"xmp:Rating="4""#), "{packet}");
        assert_eq!(read_file(&path).unwrap()[Field::City.idx()], "Boston");
        let xmp_segments = jpeg
            .segments()
            .iter()
            .filter(|s| s.contents().starts_with(JPEG_XMP_HEADER))
            .count();
        assert_eq!(xmp_segments, 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Writes edited samples into `$BATCH_EXIF_SAMPLES` for checking with other tools:
    /// `BATCH_EXIF_SAMPLES=/tmp/x cargo test write_samples -- --ignored`
    #[test]
    #[ignore]
    fn write_samples() {
        let out =
            PathBuf::from(std::env::var("BATCH_EXIF_SAMPLES").expect("set BATCH_EXIF_SAMPLES"));
        fs::create_dir_all(&out).unwrap();
        let mut e: Edits = std::array::from_fn(|_| Action::Keep);
        for (f, v) in [
            (Field::Date, "1950:06:21"),
            (Field::Time, "14:30:00"),
            (Field::Latitude, "-33.868800"),
            (Field::Longitude, "151.209300"),
            (Field::Altitude, "-12.7"),
            (Field::Caption, "Smith & Jones <wedding>"),
            (Field::City, "Salem & Peabody"),
            (Field::Sublocation, "Old Church"),
            (Field::People, "Smith, John; Doe, Jane"),
        ] {
            e[f.idx()] = Action::Set(v.into());
        }
        for name in ["tiny.jpg", "tiny.png", "tiny.tif"] {
            let path = out.join(name);
            fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("src/testdata")
                    .join(name),
                &path,
            )
            .unwrap();
            write_file(&path, &e).unwrap();
        }
    }
}
