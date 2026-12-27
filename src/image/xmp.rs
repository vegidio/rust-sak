//! Edits XMP packets where a container depends on what is in them: JPEG, which stores a large one in two parts, and
//! gain maps, which are declared there.
//!
//! A packet is RDF: `rdf:RDF` holds any number of `rdf:Description` elements about the same picture, and its properties
//! are their attributes and children. Several descriptions mean the same as one with all their properties, which is what
//! makes it safe to add and move them. Everything not touched keeps its exact text.

use std::fmt::Write;
use std::ops::Range;

use roxmltree::{Document, Node};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const XMP_NOTE: &str = "http://ns.adobe.com/xmp/note/";
/// The properties of a gain map.
pub(super) const HDRGM: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";
/// The list of the images and videos appended to a JPEG, with their lengths.
const CONTAINER: &str = "http://ns.google.com/photos/1.0/container/";
const CONTAINER_ITEM: &str = "http://ns.google.com/photos/1.0/container/item/";

/// Parses a packet, and returns the text that positions in the document refer to. `None` for one that is not UTF-8 or not well formed.
fn parse(xmp: &[u8]) -> Option<(&str, Document<'_>)> {
    let text = std::str::from_utf8(xmp).ok()?;
    // Some writers pad with NUL bytes, which XML does not allow.
    let text = text.trim_end_matches('\0').trim_start_matches('\u{FEFF}');
    Some((text, Document::parse(text).ok()?))
}

fn rdf<'a, 'input>(document: &'a Document<'input>) -> Option<Node<'a, 'input>> {
    document.descendants().find(|node| node.has_tag_name((RDF, "RDF")))
}

fn descriptions<'a, 'input: 'a>(rdf: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    rdf.children().filter(|node| node.has_tag_name((RDF, "Description")))
}

/// `text` with each range replaced. One inside another goes with it.
fn replace(text: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (range, new) in edits {
        if range.start < at {
            continue;
        }
        out.push_str(&text[at..range.start]);
        out.push_str(&new);
        at = range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// Where to put another description inside `rdf`, and the text to put around it.
fn insertion(rdf: Node<'_, '_>, text: &str, content: &str) -> (Range<usize>, String) {
    let range = rdf.range();
    let element = &text[range.clone()];
    match element.strip_suffix("/>") {
        // An empty element has to be opened up first.
        Some(open) => {
            let name: String = element[1..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '/' | '>'))
                .collect();
            (range.start + open.len()..range.end, format!(">{content}</{name}>"))
        }
        None => {
            let at = range.start + element.rfind("</").unwrap_or(element.len());
            (at..at, content.to_owned())
        }
    }
}

fn escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

/// The start tag of an element. A `>` may also be in the value of an attribute.
fn start_tag(element: &str) -> &str {
    let mut quote = None;
    let end = element.find(|c| {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), _) if open == c => quote = None,
            _ => {}
        }
        quote.is_none() && c == '>'
    });
    &element[..end.unwrap_or(element.len())]
}

/// An element that declares every namespace in force where it is, so that it means the same anywhere.
fn standalone(node: Node<'_, '_>, text: &str) -> String {
    let element = &text[node.range()];
    let name_end = element
        .find(|c: char| c.is_whitespace() || matches!(c, '/' | '>'))
        .unwrap_or(element.len());
    [
        &element[..name_end],
        &inherited_namespaces(node, text),
        &element[name_end..],
    ]
    .concat()
}

/// The namespace declarations in force at `node`, as attributes, except those its own start tag makes.
fn inherited_namespaces(node: Node<'_, '_>, text: &str) -> String {
    let start_tag = start_tag(&text[node.range()]);
    node.namespaces()
        .filter(|namespace| namespace.name() != Some("xml"))
        .map(|namespace| {
            let name = namespace
                .name()
                .map_or("xmlns".to_owned(), |name| format!("xmlns:{name}"));
            (name, namespace.uri())
        })
        .filter(|(name, _)| !start_tag.contains(&format!("{name}=")))
        .fold(String::new(), |mut out, (name, uri)| {
            let _ = write!(out, " {name}=\"{}\"", escape(uri));
            out
        })
}

/// The range of an attribute or element with the whitespace in front of it.
fn with_leading_space(text: &str, range: Range<usize>) -> Range<usize> {
    text[..range.start].trim_end().len()..range.end
}

// ── Extended XMP ───────────────────────────────────────────────────────────────────────────────────────────────

/// The ID of the extended packet a standard one refers to.
pub(super) fn extended_id(xmp: &[u8]) -> Option<String> {
    let (_, document) = parse(xmp)?;
    let name = (XMP_NOTE, "HasExtendedXMP");
    document.descendants().find_map(|node| {
        let value = if node.has_tag_name(name) {
            node.text()
        } else {
            node.attribute(name)
        };
        value.map(|value| value.trim().to_owned())
    })
}

/// Removes the reference to an extended packet, and adds what is in `extended`, if it was found. `None` if either
/// cannot be parsed.
pub(super) fn merge(standard: &[u8], extended: Option<&[u8]>) -> Option<Vec<u8>> {
    let (text, document) = parse(standard)?;
    let name = (XMP_NOTE, "HasExtendedXMP");

    let mut edits: Vec<_> = document
        .descendants()
        .flat_map(|node| {
            let attribute = node.attribute_node(name).map(|attribute| attribute.range());
            attribute.or_else(|| node.has_tag_name(name).then(|| node.range()))
        })
        .map(|range| (with_leading_space(text, range), String::new()))
        .collect();

    if let Some(extended) = extended {
        let (extended_text, extended) = parse(extended)?;
        let mut content = String::new();
        for description in descriptions(rdf(&extended)?) {
            content.push_str(&standalone(description, extended_text));
        }
        edits.push(insertion(rdf(&document)?, text, &content));
    }
    Some(replace(text, edits).into_bytes())
}

/// Splits a packet that is too long for one JPEG segment into a standard packet of at most `max` bytes and an extended
/// one with the largest properties, which the standard one refers to by the ID `id` makes of it.
///
/// `None` if there is no way to: the packet cannot be parsed, or what has to stay is too long by itself.
pub(super) fn split(xmp: &[u8], max: usize, id: impl Fn(&[u8]) -> String) -> Option<(Vec<u8>, Vec<u8>)> {
    let (text, document) = parse(xmp)?;
    let rdf = rdf(&document)?;
    let note = |id: &str| {
        format!(
            r#"<rdf:Description xmlns:rdf="{RDF}" rdf:about="" xmlns:xmpNote="{XMP_NOTE}" xmpNote:HasExtendedXMP="{id}"/>"#
        )
    };

    // What says how the file is put together has to be in the part every reader looks at.
    let mut properties: Vec<_> = descriptions(rdf)
        .flat_map(|description| description.children().filter(Node::is_element))
        .filter(|node| !matches!(node.tag_name().namespace(), Some(HDRGM | CONTAINER | XMP_NOTE)))
        .collect();
    properties.sort_by_key(|node| std::cmp::Reverse(node.range().len()));

    let mut length = text.len() + note(&"0".repeat(32)).len();
    let mut edits = Vec::new();
    let mut moved = String::new();
    for property in properties {
        if length <= max {
            break;
        }
        length -= property.range().len();
        edits.push((property.range(), String::new()));
        let about = property
            .parent()
            .and_then(|description| description.attribute((RDF, "about")))
            .unwrap_or_default();
        let _ = write!(
            moved,
            r#"<rdf:Description xmlns:rdf="{RDF}" rdf:about="{}">{}</rdf:Description>"#,
            escape(about),
            standalone(property, text)
        );
    }
    if length > max {
        return None;
    }

    let extended =
        format!(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}">{moved}</rdf:RDF></x:xmpmeta>"#)
            .into_bytes();
    edits.push(insertion(rdf, text, &note(&id(&extended))));
    Some((replace(text, edits).into_bytes(), extended))
}

// ── Gain maps ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Whether a packet says its picture has, or is, a gain map.
pub(super) fn declares_gain_map(xmp: &[u8]) -> bool {
    parse(xmp).is_some_and(|(_, document)| {
        document
            .descendants()
            .any(|node| gain_map_property(node, "Version").is_some())
    })
}

/// Removes what a packet says about other images in the same file: that there is a gain map, and where. That is never
/// true of a new file made from the picture alone. A packet that cannot be parsed is returned as it is.
pub(super) fn without_container(xmp: Vec<u8>) -> Vec<u8> {
    let Some((text, document)) = parse(&xmp) else {
        return xmp;
    };

    let mut edits = Vec::new();
    for description in document
        .descendants()
        .filter(|node| node.has_tag_name((RDF, "Description")))
    {
        let attributes = description
            .attributes()
            .filter(|attribute| attribute.namespace() == Some(HDRGM));
        edits.extend(attributes.map(|attribute| attribute.range()));
        let children = description
            .children()
            .filter(|node| node.tag_name().namespace() == Some(HDRGM) || node.has_tag_name((CONTAINER, "Directory")));
        edits.extend(children.map(|node| node.range()));
    }
    if edits.is_empty() {
        return xmp;
    }

    let edits = edits
        .into_iter()
        .map(|range| (with_leading_space(text, range), String::new()));
    let edited = replace(text, edits.collect());

    // Some readers take the declaration of the namespace for a declaration of a gain map.
    let mut out = edited.clone();
    for quote in ['"', '\''] {
        let uri = format!("={quote}{HDRGM}{quote}");
        while let Some(at) = out.find(&uri) {
            let start = out[..at].rfind(char::is_whitespace).unwrap_or(at);
            let start = out[..start].trim_end().len();
            out.replace_range(start..at + uri.len(), "");
        }
    }
    // It is still needed if something else in the packet uses it.
    if parse(out.as_bytes()).is_none() { edited } else { out }.into_bytes()
}

/// Adds to a packet, or to a new one, that a gain map of `length` bytes follows the picture. `None` if the packet cannot
/// be parsed.
pub(super) fn with_gain_map(xmp: Option<&[u8]>, length: usize) -> Option<Vec<u8>> {
    let item =
        |attributes: &str| format!(r#"<rdf:li rdf:parseType="Resource"><Container:Item {attributes}/></rdf:li>"#);
    let content = format!(
        r#"<rdf:Description xmlns:rdf="{RDF}" rdf:about="" xmlns:hdrgm="{HDRGM}" xmlns:Container="{CONTAINER}" xmlns:Item="{CONTAINER_ITEM}" hdrgm:Version="1.0"><Container:Directory><rdf:Seq>{}{}</rdf:Seq></Container:Directory></rdf:Description>"#,
        item(r#"Item:Semantic="Primary" Item:Mime="image/jpeg""#),
        item(&format!(
            r#"Item:Semantic="GainMap" Item:Mime="image/jpeg" Item:Length="{length}""#
        )),
    );
    let Some(xmp) = xmp else {
        return Some(packet(&content).into_bytes());
    };

    let xmp = without_container(xmp.to_vec());
    let (text, document) = parse(&xmp)?;
    Some(replace(text, vec![insertion(rdf(&document)?, text, &content)]).into_bytes())
}

/// A packet with `content` in its `rdf:RDF`.
pub(super) fn packet(content: &str) -> String {
    format!(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}">{content}</rdf:RDF></x:xmpmeta>"#)
}

fn gain_map_property(node: Node<'_, '_>, name: &str) -> Option<Vec<String>> {
    if let Some(value) = node.attribute((HDRGM, name)) {
        return Some(vec![value.trim().to_owned()]);
    }
    let element = node.children().find(|child| child.has_tag_name((HDRGM, name)))?;
    let items: Vec<_> = element
        .descendants()
        .filter(|node| node.has_tag_name((RDF, "li")))
        .collect();
    let items = if items.is_empty() { vec![element] } else { items };
    Some(
        items
            .iter()
            .map(|item| item.text().unwrap_or_default().trim().to_owned())
            .collect(),
    )
}

/// Looks up properties of a gain map by name, each as one value or one per channel. `None` if the packet has none.
pub(super) fn gain_map_properties(xmp: &[u8], names: &[&str]) -> Option<Vec<Option<Vec<String>>>> {
    let (_, document) = parse(xmp)?;
    let node = document
        .descendants()
        .find(|node| gain_map_property(*node, "Version").is_some())?;
    Some(names.iter().map(|name| gain_map_property(node, name)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(_: &[u8]) -> String {
        "0123456789ABCDEF0123456789ABCDEF".into()
    }

    /// Every property in a packet: its name, and its value or the text inside it.
    fn properties(xmp: &[u8]) -> Vec<(String, String)> {
        let (_, document) = parse(xmp).unwrap();
        let mut found = Vec::new();
        for description in descriptions(rdf(&document).unwrap()) {
            let attributes = description.attributes().filter(|a| a.name() != "about");
            found.extend(attributes.map(|a| (a.name().to_owned(), a.value().to_owned())));
            let elements = description.children().filter(Node::is_element);
            found.extend(elements.map(|e| {
                let text: String = e
                    .descendants()
                    .filter_map(|n| n.is_text().then(|| n.text()).flatten())
                    .collect();
                (e.tag_name().name().to_owned(), text)
            }));
        }
        found.sort();
        found
    }

    fn large() -> Vec<u8> {
        format!(
            r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><r:RDF xmlns:r="{RDF}" xmlns:p="urn:p"><r:Description r:about="" xmlns:q="urn:q" q:Small="a&amp;b"><p:Big>{}</p:Big><p:Tiny>t</p:Tiny><q:Next q:x="1">{}</q:Next></r:Description></r:RDF></x:xmpmeta><?xpacket end="w"?>"#,
            "b".repeat(5000),
            "n".repeat(4000)
        )
        .into_bytes()
    }

    #[test]
    fn a_packet_comes_back_together_after_a_split() {
        let xmp = large();
        for max in [2000, 6000] {
            let (standard, extended) = split(&xmp, max, id).unwrap();
            assert!(standard.len() <= max, "{} > {max}", standard.len());
            assert_eq!(
                extended_id(&standard).as_deref(),
                Some("0123456789ABCDEF0123456789ABCDEF")
            );

            let merged = merge(&standard, Some(&extended)).unwrap();
            assert_eq!(extended_id(&merged), None);
            assert_eq!(properties(&merged), properties(&xmp));
        }
        assert!(split(&xmp, 300, id).is_none());
    }

    #[test]
    fn a_reference_to_a_missing_part_is_removed() {
        let (standard, _) = split(&large(), 2000, id).unwrap();
        let merged = merge(&standard, None).unwrap();
        assert_eq!(extended_id(&merged), None);
        assert_eq!(properties(&merged).len(), 2);
    }

    #[test]
    fn a_gain_map_is_declared_and_undeclared() {
        let empty = format!(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="{RDF}"/></x:xmpmeta>"#);
        for source in [None, Some(large()), Some(empty.into_bytes())] {
            let declared = with_gain_map(source.as_deref(), 1234).unwrap();
            assert!(declares_gain_map(&declared));
            assert!(String::from_utf8_lossy(&declared).contains(r#"Item:Length="1234""#));

            let again = with_gain_map(Some(&declared), 99).unwrap();
            let text = String::from_utf8_lossy(&again);
            assert_eq!(text.matches("Item:Length").count(), 1);

            let plain = without_container(declared);
            assert!(!declares_gain_map(&plain));
            assert!(!String::from_utf8_lossy(&plain).contains("hdr-gain-map"));
            if let Some(source) = source {
                assert_eq!(properties(&plain), properties(&source));
            }
        }
    }

    #[test]
    fn a_packet_that_says_nothing_of_the_container_keeps_its_bytes() {
        for xmp in [large(), b"not xml".to_vec(), vec![0xFF, 0xFE]] {
            assert_eq!(without_container(xmp.clone()), xmp);
        }
    }
}
