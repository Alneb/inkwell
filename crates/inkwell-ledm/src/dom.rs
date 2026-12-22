//! A tiny element tree over quick-xml, keyed by *local* names: LEDM documents mix several HP
//! namespaces and prefixes, and inkwell only cares about element names and text.

use quick_xml::events::Event;

#[derive(Debug, thiserror::Error)]
#[error("XML: {0}")]
pub struct XmlError(pub String);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub name: String,
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    pub fn parse(xml: &str) -> Result<Element, XmlError> {
        let mut reader = quick_xml::Reader::from_str(xml);
        let mut stack: Vec<Element> = vec![Element { name: "#document".into(), ..Default::default() }];
        let local = |raw: &str| raw.to_string();
        loop {
            match reader.read_event().map_err(|e| XmlError(e.to_string()))? {
                Event::Start(e) => stack.push(Element { name: local(e.local_name().as_ref()), ..Default::default() }),
                Event::Empty(e) => {
                    let el = Element { name: local(e.local_name().as_ref()), ..Default::default() };
                    stack.last_mut().unwrap().children.push(el);
                }
                Event::End(_) => {
                    let el = stack.pop().unwrap();
                    let parent = stack.last_mut().ok_or_else(|| XmlError("unbalanced end tag".into()))?;
                    parent.children.push(el);
                }
                Event::Text(t) => stack.last_mut().unwrap().text.push_str(&t.xml10_content()),
                Event::CData(t) => stack.last_mut().unwrap().text.push_str(&t),
                Event::GeneralRef(r) => {
                    let s = match r.resolve_char_ref().map_err(|e| XmlError(e.to_string()))? {
                        Some(c) => c.to_string(),
                        None => match &*r {
                            "amp" => "&".into(),
                            "lt" => "<".into(),
                            "gt" => ">".into(),
                            "quot" => "\"".into(),
                            "apos" => "'".into(),
                            other => return Err(XmlError(format!("unknown entity &{other};"))),
                        },
                    };
                    stack.last_mut().unwrap().text.push_str(&s);
                }
                Event::Eof => break,
                _ => {}
            }
        }
        if stack.len() != 1 {
            return Err(XmlError("unclosed element".into()));
        }
        let mut doc = stack.pop().unwrap();
        match doc.children.len() {
            1 => Ok(doc.children.pop().unwrap()),
            n => Err(XmlError(format!("{n} root elements"))),
        }
    }

    pub fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }
    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    /// Trimmed text of the first child with this name.
    pub fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim())
    }
    /// Depth-first search for the first descendant with this name.
    pub fn find(&self, name: &str) -> Option<&Element> {
        self.children.iter().find_map(|c| if c.name == name { Some(c) } else { c.find(name) })
    }
    pub fn find_all<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            }
            c.find_all(name, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names_text_and_entities() {
        let x = r#"<?xml version="1.0"?><!-- c --><a:Root xmlns:a="u"><a:B>x &amp; y&#33;</a:B><C/><B> z </B></a:Root>"#;
        let r = Element::parse(x).unwrap();
        assert_eq!(r.name, "Root");
        assert_eq!(r.text_of("B"), Some("x & y!"));
        assert_eq!(r.children_named("B").count(), 2);
        assert!(r.child("C").is_some());
    }

    #[test]
    fn rejects_broken() {
        assert!(Element::parse("<a><b></a>").is_err());
        assert!(Element::parse("<a/><b/>").is_err());
    }
}
