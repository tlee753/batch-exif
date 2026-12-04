//! Reading and editing XMP packets.
//!
//! Properties are matched by namespace URI, not prefix, so packets written by other tools
//! (e.g. `Iptc4xmpCore:Location` instead of `iptcCore:Location`) are read and updated
//! correctly. Editing rewrites only the properties being changed: everything else in the
//! packet (ratings, keywords, face regions, history, …) passes through untouched.

use crate::fields::Field;
use quick_xml::escape::escape;
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::name::{Namespace, PrefixDeclaration, QName, ResolveResult};
use quick_xml::reader::NsReader;
use quick_xml::writer::Writer;

const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

pub struct Prop {
    pub field: Field,
    ns: &'static str,
    local: &'static str,
    /// Prefix to declare when the packet doesn't already bind this namespace.
    prefix: &'static str,
    /// Stored as an unordered list (`rdf:Bag`) instead of a single value.
    pub bag: bool,
}

const PS: &str = "http://ns.adobe.com/photoshop/1.0/";

pub const PROPS: [Prop; 5] = [
    Prop {
        field: Field::City,
        ns: PS,
        local: "City",
        prefix: "photoshop",
        bag: false,
    },
    Prop {
        field: Field::State,
        ns: PS,
        local: "State",
        prefix: "photoshop",
        bag: false,
    },
    Prop {
        field: Field::Country,
        ns: PS,
        local: "Country",
        prefix: "photoshop",
        bag: false,
    },
    Prop {
        field: Field::Sublocation,
        ns: "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/",
        local: "Location",
        prefix: "Iptc4xmpCore",
        bag: false,
    },
    Prop {
        field: Field::People,
        ns: "http://purl.org/dc/elements/1.1/",
        local: "subject",
        prefix: "dc",
        bag: true,
    },
];

/// A minimal packet to start from when a file has no XMP yet.
pub const EMPTY_PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">
  <rdf:Description rdf:about=\"\"/>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end=\"w\"?>";

/// New values for each of [`PROPS`]: `None` = leave alone, `Some(empty)` = remove.
pub type Updates = [Option<Vec<String>>; 5];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Prop(usize),
    RdfLi,
    RdfDescription,
    RdfRoot,
    Other,
}

fn classify(ns: &ResolveResult, local: &[u8]) -> Kind {
    let ResolveResult::Bound(Namespace(uri)) = ns else {
        return Kind::Other;
    };
    if *uri == NS_RDF.as_bytes() {
        return match local {
            b"li" => Kind::RdfLi,
            b"Description" => Kind::RdfDescription,
            b"RDF" => Kind::RdfRoot,
            _ => Kind::Other,
        };
    }
    PROPS
        .iter()
        .position(|p| p.ns.as_bytes() == *uri && p.local.as_bytes() == local)
        .map_or(Kind::Other, Kind::Prop)
}

fn attr_prop(reader: &NsReader<&[u8]>, key: QName) -> Option<usize> {
    let (ns, local) = reader.resolve_attribute(key);
    match classify(&ns, local.as_ref()) {
        Kind::Prop(i) => Some(i),
        _ => None,
    }
}

/// The prefix currently bound to `uri`, if any.
fn prefix_for(reader: &NsReader<&[u8]>, uri: &str) -> Option<String> {
    reader.prefixes().find_map(|(decl, ns)| match decl {
        PrefixDeclaration::Named(p) if ns.as_ref() == uri.as_bytes() => {
            Some(String::from_utf8_lossy(p).into_owned())
        }
        _ => None,
    })
}

fn err(e: impl std::fmt::Display) -> String {
    format!("malformed XMP ({e})")
}

fn utf8(b: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(b).map_err(err)
}

/// XMP is sometimes padded with NULs after the packet.
fn clean(xml: &str) -> &str {
    xml.trim_end_matches('\0')
}

fn kind_of(ns: &ResolveResult, event: &Event) -> Kind {
    match event {
        Event::Start(e) | Event::Empty(e) => classify(ns, e.local_name().as_ref()),
        Event::End(e) => classify(ns, e.local_name().as_ref()),
        _ => Kind::Other,
    }
}

/// An open property element while reading.
struct Open {
    prop: usize,
    depth: usize,
    text: String,
    items: Vec<String>,
    item: Option<String>,
}

/// Reads [`PROPS`] from a packet, in element or attribute form. Bags are joined with "; ".
pub fn read(xml: &str) -> Result<[String; 5], String> {
    let mut values: [Vec<String>; 5] = Default::default();
    let mut reader = NsReader::from_str(clean(xml));
    let mut cur: Option<Open> = None;

    loop {
        let (ns, event) = reader.read_resolved_event().map_err(err)?;
        let kind = kind_of(&ns, &event);
        match event {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) if cur.is_none() => {
                for a in e.attributes().with_checks(false) {
                    let a = a.map_err(err)?;
                    if let Some(i) = attr_prop(&reader, a.key) {
                        values[i].push(a.unescape_value().map_err(err)?.trim().to_string());
                    }
                }
                if let (Kind::Prop(prop), Event::Start(_)) = (kind, &event) {
                    cur = Some(Open {
                        prop,
                        depth: 0,
                        text: String::new(),
                        items: Vec::new(),
                        item: None,
                    });
                }
            }
            Event::Start(_) => {
                let o = cur.as_mut().expect("inside a property");
                o.depth += 1;
                if kind == Kind::RdfLi {
                    o.item = Some(String::new());
                }
            }
            Event::End(_) => {
                let Some(o) = cur.as_mut() else { continue };
                if o.depth > 0 {
                    o.depth -= 1;
                    if kind == Kind::RdfLi
                        && let Some(item) = o.item.take()
                        && !item.trim().is_empty()
                    {
                        o.items.push(item.trim().to_string());
                    }
                    continue;
                }
                let o = cur.take().expect("checked above");
                if !o.items.is_empty() {
                    values[o.prop].extend(o.items);
                } else if !o.text.trim().is_empty() {
                    values[o.prop].push(o.text.trim().to_string());
                }
            }
            Event::Text(t) => {
                if let Some(o) = cur.as_mut() {
                    let s = t.unescape().map_err(err)?;
                    o.item.as_mut().unwrap_or(&mut o.text).push_str(&s);
                }
            }
            Event::CData(c) => {
                if let Some(o) = cur.as_mut() {
                    let s = utf8(&c)?;
                    o.item.as_mut().unwrap_or(&mut o.text).push_str(s);
                }
            }
            _ => {}
        }
    }

    Ok(std::array::from_fn(|i| {
        let v = std::mem::take(&mut values[i]);
        if PROPS[i].bag {
            v.join("; ")
        } else {
            v.into_iter().find(|s| !s.is_empty()).unwrap_or_default()
        }
    }))
}

/// XML for the new values, using `prefix(i)` for each property and `rdf` for list items.
fn new_props_xml(updates: &Updates, prefix: impl Fn(usize) -> String, rdf: &str) -> String {
    let mut out = String::new();
    for (i, vals) in updates.iter().enumerate() {
        let Some(vals) = vals.as_ref().filter(|v| !v.is_empty()) else {
            continue;
        };
        let name = format!("{}:{}", prefix(i), PROPS[i].local);
        if PROPS[i].bag {
            out += &format!("\n   <{name}>\n    <{rdf}:Bag>");
            for v in vals {
                out += &format!("\n     <{rdf}:li>{}</{rdf}:li>", escape(v.as_str()));
            }
            out += &format!("\n    </{rdf}:Bag>\n   </{name}>");
        } else {
            out += &format!("\n   <{name}>{}</{name}>", escape(vals[0].as_str()));
        }
    }
    out
}

/// Applies `updates` to a packet, leaving everything else as it was.
/// Changed properties are removed wherever they appear (element or attribute form),
/// and new values are added to the first `rdf:Description`.
pub fn merge(xml: &str, updates: &Updates) -> Result<String, String> {
    let has_new = updates
        .iter()
        .any(|u| u.as_ref().is_some_and(|v| !v.is_empty()));
    let mut reader = NsReader::from_str(clean(xml));
    let mut w = Writer::new(Vec::new());
    let write = |w: &mut Writer<Vec<u8>>, e: Event| w.write_event(e).map_err(err);
    let mut skip: Option<usize> = None;
    let mut inserted = false;
    let mut rdf_prefix = String::from("rdf");

    loop {
        let (ns, event) = reader.read_resolved_event().map_err(err)?;
        let kind = kind_of(&ns, &event);

        // Dropping a property element that is being replaced, children and all.
        if let Some(depth) = skip.as_mut() {
            match event {
                Event::Start(_) => *depth += 1,
                Event::End(_) if *depth == 0 => skip = None,
                Event::End(_) => *depth -= 1,
                Event::Eof => return Err(err("unexpected end of packet")),
                _ => {}
            }
            continue;
        }

        let (start, is_empty) = match event {
            Event::Eof => break,
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(e) => {
                if kind == Kind::RdfRoot && !inserted && has_new {
                    // No rdf:Description at all: add one.
                    let rdf = &rdf_prefix;
                    let mut decls = String::new();
                    for p in &PROPS {
                        let d = format!(" xmlns:{}=\"{}\"", p.prefix, p.ns);
                        if !decls.contains(&d) {
                            decls += &d;
                        }
                    }
                    let body = new_props_xml(updates, |i| PROPS[i].prefix.to_string(), rdf);
                    let raw = format!(
                        "  <{rdf}:Description {rdf}:about=\"\"{decls}>{body}\n  </{rdf}:Description>\n "
                    );
                    write(&mut w, Event::Text(BytesText::from_escaped(raw)))?;
                    inserted = true;
                }
                write(&mut w, Event::End(e))?;
                continue;
            }
            other => {
                write(&mut w, other)?;
                continue;
            }
        };

        if let Kind::Prop(i) = kind
            && updates[i].is_some()
        {
            if !is_empty {
                skip = Some(0);
            }
            continue;
        }
        if kind == Kind::RdfRoot
            && let Some(p) = start.name().prefix()
        {
            rdf_prefix = utf8(p.as_ref())?.to_string();
        }

        let mut removed = false;
        let mut kept: Vec<(String, String)> = Vec::new();
        for a in start.attributes().with_checks(false) {
            let a = a.map_err(err)?;
            if attr_prop(&reader, a.key).is_some_and(|i| updates[i].is_some()) {
                removed = true;
            } else {
                kept.push((
                    utf8(a.key.as_ref())?.to_string(),
                    a.unescape_value().map_err(err)?.into_owned(),
                ));
            }
        }

        let insert_here = kind == Kind::RdfDescription && !inserted && has_new;
        if !removed && !insert_here {
            write(
                &mut w,
                if is_empty {
                    Event::Empty(start)
                } else {
                    Event::Start(start)
                },
            )?;
            continue;
        }

        let name = utf8(start.name().as_ref())?.to_string();
        let mut out = BytesStart::new(name.clone());
        for (k, v) in &kept {
            out.push_attribute((k.as_str(), v.as_str()));
        }

        if !insert_here {
            write(
                &mut w,
                if is_empty {
                    Event::Empty(out)
                } else {
                    Event::Start(out)
                },
            )?;
            continue;
        }

        // Use the packet's own prefixes where it has them; declare ours otherwise.
        let mut prefixes = Vec::new();
        for p in &PROPS {
            let pf = match prefix_for(&reader, p.ns) {
                Some(pf) => pf,
                None => {
                    let decl = format!("xmlns:{}", p.prefix);
                    if !kept.iter().any(|(k, _)| *k == decl) {
                        kept.push((decl.clone(), p.ns.to_string()));
                        out.push_attribute((decl.as_str(), p.ns));
                    }
                    p.prefix.to_string()
                }
            };
            prefixes.push(pf);
        }
        let rdf = prefix_for(&reader, NS_RDF).unwrap_or_else(|| rdf_prefix.clone());
        let body = new_props_xml(updates, |i| prefixes[i].clone(), &rdf);

        write(&mut w, Event::Start(out))?;
        write(
            &mut w,
            Event::Text(BytesText::from_escaped(
                body + if is_empty { "\n  " } else { "" },
            )),
        )?;
        if is_empty {
            write(&mut w, Event::End(BytesEnd::new(name)))?;
        }
        inserted = true;
    }

    if has_new && !inserted {
        return Err(err("no rdf:RDF element"));
    }
    String::from_utf8(w.into_inner()).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADOBE: &str = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
    xmlns:Iptc4xmpCore="http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
    xmp:Rating="5"
    photoshop:City="Salem &amp; Peabody"
    Iptc4xmpCore:Location="Old Church">
   <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Wedding</rdf:li></rdf:Alt></dc:title>
   <photoshop:Country>USA</photoshop:Country>
   <dc:subject>
    <rdf:Bag>
     <rdf:li>Smith, John</rdf:li>
     <rdf:li>Doe, Jane</rdf:li>
    </rdf:Bag>
   </dc:subject>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#;

    fn set(city: &str) -> Updates {
        [Some(vec![city.into()]), None, None, None, None]
    }

    #[test]
    fn reads_attribute_and_element_forms() {
        let v = read(ADOBE).unwrap();
        assert_eq!(
            v,
            [
                "Salem & Peabody",
                "",
                "USA",
                "Old Church",
                "Smith, John; Doe, Jane"
            ]
        );
    }

    #[test]
    fn reads_packets_written_by_older_versions() {
        let old = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:iptcCore="http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/">
   <iptcCore:Location>Park</iptcCore:Location>
  </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(read(old).unwrap()[3], "Park");
    }

    #[test]
    fn merge_keeps_everything_else() {
        let mut u: Updates = set("Boston");
        u[4] = Some(vec!["A & B".into(), "<C>".into()]);
        let out = merge(ADOBE, &u).unwrap();
        assert!(out.contains(r#"xmp:Rating="5""#), "{out}");
        assert!(out.contains("Wedding"));
        assert!(out.contains("<?xpacket end=\"w\"?>"));
        assert!(!out.contains("Salem"));
        assert_eq!(
            read(&out).unwrap(),
            ["Boston", "", "USA", "Old Church", "A & B; <C>"]
        );
        // Uses the packet's existing prefix rather than declaring a new one.
        assert!(out.contains("<photoshop:City>Boston</photoshop:City>"));
        assert_eq!(out.matches("xmlns:photoshop").count(), 1);
    }

    #[test]
    fn merge_removes() {
        let u: Updates = [Some(vec![]), None, Some(vec![]), Some(vec![]), Some(vec![])];
        let out = merge(ADOBE, &u).unwrap();
        assert_eq!(read(&out).unwrap(), ["", "", "", "", ""]);
        assert!(out.contains(r#"xmp:Rating="5""#));
        assert!(out.contains("Wedding"));
    }

    #[test]
    fn merge_into_empty_packet_escapes() {
        let out = merge(EMPTY_PACKET, &set("Smith & Jones <\"x\">")).unwrap();
        assert_eq!(read(&out).unwrap()[0], "Smith & Jones <\"x\">");
        assert!(out.starts_with("<?xpacket begin=\"\u{feff}\""));
    }

    #[test]
    fn merge_without_description() {
        let xml = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"></rdf:RDF></x:xmpmeta>"#;
        let out = merge(xml, &set("Boston")).unwrap();
        assert_eq!(read(&out).unwrap()[0], "Boston");
    }

    #[test]
    fn nothing_to_do_is_identity() {
        assert_eq!(merge(ADOBE, &Default::default()).unwrap(), ADOBE);
    }

    #[test]
    fn malformed_is_an_error() {
        assert!(read("<x:xmpmeta><a>Smith & Jones</b></x:xmpmeta>").is_err());
        assert!(merge("<rdf:RDF xmlns:rdf=\"x\"><a></b></rdf:RDF>", &set("x")).is_err());
    }
}
