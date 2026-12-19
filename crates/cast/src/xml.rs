//! A minimal XML tree over quick-xml for UPnP documents.
//!
//! UPnP payloads are small (device descriptions, SOAP envelopes, DIDL-Lite), so
//! materializing them into a tree keeps every parser in this crate short and readable.
//! Namespace prefixes are dropped: elements and attributes are matched by local name.

// Rust guideline compliant 2026-10-09

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::error::{Error, Result};

/// One XML element with its attributes, children and concatenated text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Element {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Element>,
    pub text: String,
}

impl Element {
    /// Parses a document and returns its root element.
    pub fn parse(xml: &str) -> Result<Self> {
        let mut reader = Reader::from_str(xml);
        let mut stack: Vec<Element> = Vec::new();
        let mut root: Option<Element> = None;
        loop {
            let event = reader.read_event().map_err(|e| Error::xml(e.to_string()))?;
            match event {
                Event::Start(start) => {
                    let element = start_element(&start)?;
                    stack.push(element);
                }
                Event::Empty(start) => {
                    let element = start_element(&start)?;
                    attach(&mut stack, &mut root, element);
                }
                Event::End(_) => {
                    let element = stack
                        .pop()
                        .ok_or_else(|| Error::xml("unbalanced closing tag"))?;
                    attach(&mut stack, &mut root, element);
                }
                Event::Text(text) => {
                    if let Some(top) = stack.last_mut() {
                        top.text
                            .push_str(&text.decode().map_err(|e| Error::xml(e.to_string()))?);
                    }
                }
                Event::CData(data) => {
                    if let Some(top) = stack.last_mut() {
                        top.text
                            .push_str(&data.decode().map_err(|e| Error::xml(e.to_string()))?);
                    }
                }
                Event::GeneralRef(reference) => {
                    if let Some(top) = stack.last_mut() {
                        if let Ok(Some(c)) = reference.resolve_char_ref() {
                            top.text.push(c);
                        } else {
                            let name = reference.decode().map_err(|e| Error::xml(e.to_string()))?;
                            match name.as_ref() {
                                "amp" => top.text.push('&'),
                                "lt" => top.text.push('<'),
                                "gt" => top.text.push('>'),
                                "quot" => top.text.push('"'),
                                "apos" => top.text.push('\''),
                                other => {
                                    top.text.push('&');
                                    top.text.push_str(other);
                                    top.text.push(';');
                                }
                            }
                        }
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if !stack.is_empty() {
            return Err(Error::xml("document ended inside an element"));
        }
        root.ok_or_else(|| Error::xml("document has no root element"))
    }

    /// The first direct child with the given local name.
    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    /// All direct children with the given local name.
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// The trimmed text of the first direct child with the given name, if non-empty.
    pub fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name)
            .map(|c| c.text.trim())
            .filter(|t| !t.is_empty())
    }

    /// The value of the attribute with the given local name.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// The first descendant (depth-first, self included) with the given local name.
    pub fn find(&self, name: &str) -> Option<&Element> {
        if self.name == name {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(name))
    }
}

fn start_element(start: &quick_xml::events::BytesStart<'_>) -> Result<Element> {
    let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
    let mut attrs = Vec::new();
    for attr in start.attributes().with_checks(false) {
        let attr = attr.map_err(|e| Error::xml(e.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.local_name().as_ref()).into_owned();
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|e| Error::xml(e.to_string()))?
            .into_owned();
        attrs.push((key, value));
    }
    Ok(Element {
        name,
        attrs,
        children: Vec::new(),
        text: String::new(),
    })
}

fn attach(stack: &mut [Element], root: &mut Option<Element>, element: Element) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(element),
        None => {
            if root.is_none() {
                *root = Some(element);
            }
        }
    }
}

/// Escapes text for inclusion in XML element content or attribute values.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_elements_and_entities() {
        let xml = r#"<?xml version="1.0"?><a:root xmlns:a="x"><b k="v&amp;w">one &amp; two&#33;</b><c/></a:root>"#;
        let root = Element::parse(xml).unwrap();
        assert_eq!(root.name, "root");
        let b = root.child("b").unwrap();
        assert_eq!(b.attr("k"), Some("v&w"));
        assert_eq!(b.text, "one & two!");
        assert!(root.child("c").is_some());
        assert!(root.find("c").is_some());
    }

    #[test]
    fn escaped_xml_in_text_is_recovered() {
        let xml = "<r><v>&lt;x a=&quot;1&quot;&gt;t&lt;/x&gt;</v></r>";
        let root = Element::parse(xml).unwrap();
        let inner = Element::parse(&root.child("v").unwrap().text).unwrap();
        assert_eq!(inner.attr("a"), Some("1"));
        assert_eq!(inner.text, "t");
    }

    #[test]
    fn rejects_truncated_documents() {
        assert!(Element::parse("<a><b></b>").is_err());
        assert!(Element::parse("").is_err());
    }

    #[test]
    fn escape_covers_all_specials() {
        assert_eq!(
            escape(r#"<a & 'b' "c">"#),
            "&lt;a &amp; &apos;b&apos; &quot;c&quot;&gt;"
        );
    }
}
