//! Document model: loading a PDF and extracting navigation data
//! (page geometry, outline/bookmarks, links and metadata).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::geom::{Pos, Rect};
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::object::{
  Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, String as PdfString,
};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::{Affine, Point};

/// Upper bound on outline/name-tree nodes visited, guarding against
/// malicious or cyclic structures.
const NODE_BUDGET: usize = 200_000;

/// Where a link or bookmark points to.
#[derive(Clone, Debug)]
pub enum LinkTarget {
  /// A page in this document; `y` is the vertical position on the page in
  /// page points (top-left origin), if the destination specifies one.
  Page { page: usize, y: Option<f32> },
  /// An external URI.
  Uri(String),
}

#[derive(Clone, Debug)]
pub struct OutlineItem {
  pub title: String,
  pub target: Option<LinkTarget>,
  pub children: Vec<OutlineItem>,
}

#[derive(Clone, Debug)]
pub struct Link {
  /// Clickable area in page points (top-left origin, unrotated).
  pub rect: Rect,
  pub target: LinkTarget,
}

#[derive(Clone, Debug)]
pub struct PageInfo {
  /// Page width/height in points, after applying the page's /Rotate.
  pub width: f32,
  pub height: f32,
}

pub enum OpenError {
  NeedsPassword,
  Other(String),
}

pub struct Document {
  pub path: PathBuf,
  pub data: Arc<Vec<u8>>,
  pub password: String,
  pdf: Pdf,
  page_map: HashMap<ObjectIdentifier, usize>,
  /// Link annotations, resolved lazily per page.
  links: HashMap<usize, Vec<Link>>,
  pub pages: Vec<PageInfo>,
  pub outline: Vec<OutlineItem>,
  pub properties: Vec<(&'static str, String)>,
}

/// Opens a PDF from raw bytes, either directly or with a password.
pub fn load_pdf(data: &Arc<Vec<u8>>, password: &str) -> Result<Pdf, LoadPdfError> {
  if password.is_empty() {
    Pdf::new(data.clone())
  } else {
    Pdf::new_with_password(data.clone(), password)
  }
}

impl Document {
  pub fn open(path: &Path, data: Arc<Vec<u8>>, password: &str) -> Result<Self, OpenError> {
    let pdf = load_pdf(&data, password).map_err(|e| match e {
      LoadPdfError::Decryption(hayro::hayro_syntax::DecryptionError::PasswordProtected) => {
        OpenError::NeedsPassword
      }
      e => OpenError::Other(e.to_string()),
    })?;

    if pdf.pages().is_empty() {
      return Err(OpenError::Other("document has no pages".into()));
    }

    let page_map: HashMap<ObjectIdentifier, usize> = pdf
      .pages()
      .iter()
      .enumerate()
      .filter_map(|(i, p)| p.raw().obj_id().map(|id| (id, i)))
      .collect();

    let outline = DestResolver::new(&pdf, &page_map).outline();
    let pages = pdf
      .pages()
      .iter()
      .map(|page| {
        let (width, height) = page.render_dimensions();
        PageInfo { width, height }
      })
      .collect();
    let properties = properties(&pdf, path, data.len());

    Ok(Self {
      path: path.to_path_buf(),
      data,
      password: password.to_string(),
      pdf,
      page_map,
      links: HashMap::new(),
      pages,
      outline,
      properties,
    })
  }

  /// Link annotations of a page (resolved on first use).
  pub fn links(&mut self, page: usize) -> &[Link] {
    let Self {
      pdf,
      page_map,
      links,
      ..
    } = self;
    links
      .entry(page)
      .or_insert_with(|| match pdf.pages().get(page) {
        Some(p) => DestResolver::new(pdf, page_map).page_links(p),
        None => Vec::new(),
      })
  }

  pub fn page_count(&self) -> usize {
    self.pages.len()
  }

  pub fn file_name(&self) -> String {
    self
      .path
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_else(|| "document.pdf".into())
  }

  pub fn title(&self) -> Option<&str> {
    self
      .properties
      .iter()
      .find(|(k, _)| *k == "Title")
      .map(|(_, v)| v.as_str())
      .filter(|t| !t.trim().is_empty())
  }
}

/// Maps PDF user space to page points with a top-left origin.
pub fn page_transform(page: &Page<'_>) -> Affine {
  page.initial_transform(true).to_kurbo()
}

struct DestResolver<'a> {
  pdf: &'a Pdf,
  catalog: Option<Dict<'a>>,
  page_map: &'a HashMap<ObjectIdentifier, usize>,
  /// PDF 1.1 style `/Dests` dictionary in the catalog.
  dests_dict: Option<Dict<'a>>,
  /// PDF 1.2+ `/Names` → `/Dests` name tree root.
  dests_tree: Option<Dict<'a>>,
}

impl<'a> DestResolver<'a> {
  fn new(pdf: &'a Pdf, page_map: &'a HashMap<ObjectIdentifier, usize>) -> Self {
    let xref = pdf.xref();
    let catalog: Option<Dict<'a>> = xref.get(xref.root_id());
    let dests_dict = catalog.as_ref().and_then(|c| c.get::<Dict<'a>>(b"Dests"));
    let dests_tree = catalog
      .as_ref()
      .and_then(|c| c.get::<Dict<'a>>(b"Names"))
      .and_then(|n| n.get::<Dict<'a>>(b"Dests"));
    Self {
      pdf,
      catalog,
      page_map,
      dests_dict,
      dests_tree,
    }
  }

  fn outline(&self) -> Vec<OutlineItem> {
    let Some(first) = self
      .catalog
      .as_ref()
      .and_then(|c| c.get::<Dict<'_>>(b"Outlines"))
      .and_then(|o| o.get::<Dict<'_>>(b"First"))
    else {
      return Vec::new();
    };
    let mut budget = NODE_BUDGET;
    let mut seen = HashSet::new();
    self.outline_level(first, 0, &mut budget, &mut seen)
  }

  fn outline_level(
    &self,
    first: Dict<'a>,
    depth: usize,
    budget: &mut usize,
    seen: &mut HashSet<ObjectIdentifier>,
  ) -> Vec<OutlineItem> {
    let mut items = Vec::new();
    let mut cur = Some(first);
    while let Some(item) = cur {
      if *budget == 0 {
        break;
      }
      *budget -= 1;
      if let Some(id) = item.obj_id()
        && !seen.insert(id)
      {
        break;
      }

      let title = item
        .get::<PdfString<'_>>(b"Title")
        .map(|s| decode_text(s.as_bytes()))
        .unwrap_or_default();
      let children = match item.get::<Dict<'_>>(b"First") {
        Some(child) if depth < 64 => self.outline_level(child, depth + 1, budget, seen),
        _ => Vec::new(),
      };
      items.push(OutlineItem {
        title: clean_title(&title),
        target: self.target_of(&item),
        children,
      });
      cur = item.get::<Dict<'_>>(b"Next");
    }
    items
  }

  fn page_links(&self, page: &Page<'a>) -> Vec<Link> {
    let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else {
      return Vec::new();
    };
    let transform = page_transform(page);
    annots
      .iter::<Dict<'_>>()
      .filter(|a| {
        a.get::<Name<'_>>(b"Subtype")
          .is_some_and(|s| s.as_str() == "Link")
      })
      .filter_map(|a| {
        let r: Vec<f32> = a.get::<Array<'_>>(b"Rect")?.iter::<f32>().collect();
        if r.len() != 4 {
          return None;
        }
        let p1 = transform * Point::new(r[0] as f64, r[1] as f64);
        let p2 = transform * Point::new(r[2] as f64, r[3] as f64);
        let rect = Rect::from_two_pos(
          Pos::new(p1.x as f32, p1.y as f32),
          Pos::new(p2.x as f32, p2.y as f32),
        );
        Some(Link {
          rect,
          target: self.target_of(&a)?,
        })
      })
      .collect()
  }

  /// Resolves the target of an outline item or link annotation.
  fn target_of(&self, dict: &Dict<'a>) -> Option<LinkTarget> {
    if let Some(dest) = dict.get::<Object<'_>>(b"Dest") {
      return self.resolve_dest(dest, 0);
    }
    let action = dict.get::<Dict<'_>>(b"A")?;
    match action.get::<Name<'_>>(b"S")?.as_str() {
      "GoTo" => self.resolve_dest(action.get::<Object<'_>>(b"D")?, 0),
      "URI" => {
        let uri = action.get::<PdfString<'_>>(b"URI")?;
        Some(LinkTarget::Uri(
          String::from_utf8_lossy(uri.as_bytes()).trim().to_string(),
        ))
      }
      _ => None,
    }
  }

  fn resolve_dest(&self, dest: Object<'a>, depth: usize) -> Option<LinkTarget> {
    if depth > 8 {
      return None;
    }
    match dest {
      Object::Array(arr) => self.dest_from_array(&arr),
      Object::Dict(d) => self.resolve_dest(d.get::<Object<'_>>(b"D")?, depth + 1),
      Object::Name(n) => self.resolve_dest(self.lookup_named(n.as_str().as_bytes())?, depth + 1),
      Object::String(s) => self.resolve_dest(self.lookup_named(s.as_bytes())?, depth + 1),
      _ => None,
    }
  }

  fn lookup_named(&self, name: &[u8]) -> Option<Object<'a>> {
    if let Some(obj) = self
      .dests_dict
      .as_ref()
      .and_then(|d| d.get::<Object<'a>>(name))
    {
      return Some(obj);
    }
    let mut node = self.dests_tree.clone()?;
    // Descend using /Limits; depth-bounded to survive malformed trees.
    for _ in 0..32 {
      if let Some(names) = node.get::<Array<'a>>(b"Names") {
        let mut it = names.raw_iter();
        while let (Some(key), Some(value)) = (it.next(), it.next()) {
          let key = match key {
            MaybeRef::NotRef(k) => k.into_string(),
            MaybeRef::Ref(r) => self.pdf.xref().get::<PdfString<'a>>(r.into()),
          };
          if key.is_some_and(|k| k.as_bytes() == name) {
            return match value {
              MaybeRef::NotRef(v) => Some(v),
              MaybeRef::Ref(r) => self.pdf.xref().get::<Object<'a>>(r.into()),
            };
          }
        }
        return None;
      }
      let kids = node.get::<Array<'a>>(b"Kids")?;
      node = kids.iter::<Dict<'a>>().find(|kid| {
        let limits: Vec<PdfString<'_>> = kid
          .get::<Array<'_>>(b"Limits")
          .map(|l| l.iter().collect())
          .unwrap_or_default();
        match limits.as_slice() {
          [lo, hi] => lo.as_bytes() <= name && name <= hi.as_bytes(),
          _ => true, // no limits: must search it
        }
      })?;
    }
    None
  }

  fn dest_from_array(&self, arr: &Array<'a>) -> Option<LinkTarget> {
    let page = match arr.raw_iter().next()? {
      MaybeRef::Ref(r) => *self.page_map.get(&ObjectIdentifier::from(r))?,
      // Some producers write a page index instead of a reference.
      MaybeRef::NotRef(obj) => usize::try_from(obj.into_i32()?).ok()?,
    };
    let pdf_page = self.pdf.pages().get(page)?;

    let rest: Vec<Object<'_>> = arr.iter::<Object<'_>>().skip(1).collect();
    let kind = rest.first().and_then(|k| k.clone().into_name());
    let top = match kind.as_ref().map(|k| k.as_str()) {
      Some("XYZ") => rest.get(2),
      Some("FitH" | "FitBH") => rest.get(1),
      Some("FitR") => rest.get(4),
      _ => None,
    }
    .and_then(|o| o.clone().into_f32());

    let y = top.map(|top| {
      let p = page_transform(pdf_page) * Point::new(0.0, top as f64);
      p.y as f32
    });
    Some(LinkTarget::Page { page, y })
  }
}

fn properties(pdf: &Pdf, path: &Path, size: usize) -> Vec<(&'static str, String)> {
  let meta = pdf.metadata();
  let text = |v: &Option<Box<[u8]>>| v.as_deref().map(decode_text).unwrap_or_default();
  let date = |d: &Option<hayro::hayro_syntax::object::DateTime>| {
    d.as_ref()
      .map(|d| {
        format!(
          "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
          d.year, d.month, d.day, d.hour, d.minute, d.second
        )
      })
      .unwrap_or_default()
  };

  vec![
    ("File", path.display().to_string()),
    ("File size", format_size(size)),
    ("PDF version", format!("{:?}", pdf.version())),
    ("Pages", pdf.pages().len().to_string()),
    ("Title", text(&meta.title)),
    ("Author", text(&meta.author)),
    ("Subject", text(&meta.subject)),
    ("Keywords", text(&meta.keywords)),
    ("Creator", text(&meta.creator)),
    ("Producer", text(&meta.producer)),
    ("Created", date(&meta.creation_date)),
    ("Modified", date(&meta.modification_date)),
  ]
}

fn format_size(bytes: usize) -> String {
  let b = bytes as f64;
  if b >= 1024.0 * 1024.0 {
    format!("{:.2} MB ({bytes} bytes)", b / (1024.0 * 1024.0))
  } else if b >= 1024.0 {
    format!("{:.1} KB ({bytes} bytes)", b / 1024.0)
  } else {
    format!("{bytes} bytes")
  }
}

fn clean_title(s: &str) -> String {
  s.chars()
    .map(|c| if c.is_control() { ' ' } else { c })
    .collect::<String>()
    .trim()
    .to_string()
}

/// Decodes a PDF text string (UTF-16BE with BOM, UTF-8 with BOM, or
/// PDFDocEncoding).
pub fn decode_text(bytes: &[u8]) -> String {
  if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
    let units: Vec<u16> = rest
      .as_chunks::<2>()
      .0
      .iter()
      .map(|c| u16::from_be_bytes([c[0], c[1]]))
      .collect();
    return String::from_utf16_lossy(&units);
  }
  if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
    let units: Vec<u16> = rest
      .as_chunks::<2>()
      .0
      .iter()
      .map(|c| u16::from_le_bytes([c[0], c[1]]))
      .collect();
    return String::from_utf16_lossy(&units);
  }
  if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
    return String::from_utf8_lossy(rest).into_owned();
  }
  bytes.iter().map(|&b| pdf_doc_char(b)).collect()
}

fn pdf_doc_char(b: u8) -> char {
  const HIGH: [char; 32] = [
    '•', '†', '‡', '…', '—', '–', 'ƒ', '⁄', '‹', '›', '−', '‰', '„', '“', '”', '‘', '’', '‚', '™',
    'ﬁ', 'ﬂ', 'Ł', 'Œ', 'Š', 'Ÿ', 'Ž', 'ı', 'ł', 'œ', 'š', 'ž', '\u{FFFD}',
  ];
  match b {
    0x80..=0x9F => HIGH[(b - 0x80) as usize],
    0xA0 => '€',
    _ => b as char,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn decodes_text_strings() {
    assert_eq!(decode_text(b"Hello"), "Hello");
    assert_eq!(decode_text(&[0xFE, 0xFF, 0x00, 0x48, 0x00, 0x69]), "Hi");
    assert_eq!(decode_text(&[0xEF, 0xBB, 0xBF, b'o', b'k']), "ok");
    assert_eq!(decode_text(&[0x80]), "•");
  }
}
