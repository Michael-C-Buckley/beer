//! Kitty's choice of the four text faces, ported from its fontconfig matcher
//! (`kitty/fonts/fontconfig.py` and `common.py`, 0.51). A family name is
//! looked up by postscript, full and family name among the monospaced fonts,
//! and the bold and italic faces are the closest weight and slant within the
//! medium face's real family. Variable families are matched as static faces.
use std::{collections::HashMap, ffi::CString, path::PathBuf, ptr};

use fontconfig::{
  CharSet,
  FC_FAMILY,
  FC_FILE,
  FC_FULLNAME,
  FC_INDEX,
  FC_MATRIX,
  FC_OUTLINE,
  FC_POSTSCRIPT_NAME,
  FC_SCALABLE,
  FC_SLANT,
  FC_SPACING,
  FC_STYLE,
  FC_VARIABLE,
  FC_WEIGHT,
  FC_WIDTH,
  Fontconfig,
  ObjectSet,
  Pattern,
  list_fonts,
};
use fontconfig_sys as fc_sys;

const WEIGHT_REGULAR: i32 = 80;
/// Kitty imports `FC_WEIGHT_SEMIBOLD` under the name `FC_WEIGHT_BOLD` for
/// scoring, while its `fc_match` asks fontconfig for the real bold, 200.
const WEIGHT_SCORED_BOLD: i32 = 180;
const WEIGHT_BOLD: i32 = 200;
const SLANT_ROMAN: i32 = 0;
const SLANT_ITALIC: i32 = 100;
const WIDTH_NORMAL: i32 = 100;
const SPACING_DUAL: i32 = 90;
const SPACING_MONO: i32 = 100;

/// One font as kitty's `pattern_as_dict` describes it, with fontconfig's
/// defaults for missing values.
#[derive(Clone, Debug, PartialEq)]
struct Descriptor {
  path:            String,
  index:           i32,
  family:          String,
  style:           String,
  full_name:       String,
  postscript_name: String,
  weight:          i32,
  width:           i32,
  slant:           i32,
  spacing:         i32,
  variable:        bool,
  synthetic_slant: bool,
}

/// A chosen face: the file, its index, and whether fontconfig asks for a
/// synthetic slant because the italic slot holds an upright face.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Choice {
  pub path:             PathBuf,
  pub index:            u32,
  pub synthetic_italic: bool,
}

#[expect(
  unsafe_code,
  reason = "the fontconfig crate wraps no boolean or matrix pattern getters"
)]
#[expect(
  clippy::float_cmp,
  reason = "fontconfig's synthetic slant rule sets an exact matrix"
)]
impl Descriptor {
  fn from_pattern(pattern: &Pattern) -> Self {
    let text = |name| pattern.get_string(name).unwrap_or_default().to_owned();
    let int = |name| pattern.get_int(name).unwrap_or(0);
    let raw = pattern.as_ptr().cast_mut();
    let mut flag: fc_sys::FcBool = 0;
    // SAFETY: `raw` is a live pattern owned by `pattern`, FC_VARIABLE is a
    // NUL-terminated object name, and `flag` outlives the call.
    let variable = unsafe {
      fc_sys::FcPatternGetBool(raw, FC_VARIABLE.as_ptr(), 0, &raw mut flag)
        == fc_sys::FcResultMatch
        && flag != 0
    };
    let mut matrix: *mut fc_sys::FcMatrix = ptr::null_mut();
    // SAFETY: as above. On a match fontconfig points `matrix` into `raw`.
    let synthetic_slant = unsafe {
      fc_sys::FcPatternGetMatrix(raw, FC_MATRIX.as_ptr(), 0, &raw mut matrix)
        == fc_sys::FcResultMatch
        && !matrix.is_null()
        && {
          let shear = &*matrix;
          !(shear.xx == 1.0
            && shear.xy == 0.0
            && shear.yx == 0.0
            && shear.yy == 1.0)
        }
    };
    Self {
      path: text(FC_FILE),
      index: int(FC_INDEX),
      family: text(FC_FAMILY),
      style: text(FC_STYLE),
      full_name: text(FC_FULLNAME),
      postscript_name: text(FC_POSTSCRIPT_NAME),
      weight: int(FC_WEIGHT),
      width: int(FC_WIDTH),
      slant: int(FC_SLANT),
      spacing: int(FC_SPACING),
      variable,
      synthetic_slant,
    }
  }

  const fn is_monospace(&self) -> bool {
    self.spacing == SPACING_MONO || self.spacing == SPACING_DUAL
  }
}

/// Kitty's `family_name_to_key`: whitespace runs collapse to one space, then
/// the name is trimmed and lowercased.
fn name_key(name: &str) -> String {
  name
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
    .to_lowercase()
}

/// The monospaced fonts, dual-width first, indexed by the three names kitty
/// matches against.
struct FontMap {
  fonts:  Vec<Descriptor>,
  family: HashMap<String, Vec<usize>>,
  ps:     HashMap<String, Vec<usize>>,
  full:   HashMap<String, Vec<usize>>,
}

fn list_spacing(fontconfig: &Fontconfig, spacing: i32) -> Vec<Descriptor> {
  let Ok(mut pattern) = Pattern::new(fontconfig) else {
    return Vec::new();
  };
  add_scalable(&mut pattern);
  if pattern.add_integer(FC_SPACING, spacing).is_err() {
    return Vec::new();
  }
  let Ok(mut objects) = ObjectSet::new(fontconfig) else {
    return Vec::new();
  };
  for name in [
    FC_FILE,
    FC_POSTSCRIPT_NAME,
    FC_FAMILY,
    FC_STYLE,
    FC_FULLNAME,
    FC_WEIGHT,
    FC_WIDTH,
    FC_SLANT,
    FC_INDEX,
    FC_SPACING,
    FC_VARIABLE,
  ] {
    if objects.add(name).is_err() {
      return Vec::new();
    }
  }
  list_fonts(&pattern, Some(&objects)).map_or_else(
    |_| Vec::new(),
    |set| {
      set
        .iter()
        .map(|font| Descriptor::from_pattern(&font))
        .collect()
    },
  )
}

impl FontMap {
  fn new(fontconfig: &Fontconfig) -> Self {
    let mut fonts = list_spacing(fontconfig, SPACING_DUAL);
    fonts.extend(list_spacing(fontconfig, SPACING_MONO));
    fonts.retain(|font| !font.path.is_empty());
    let mut map = Self {
      fonts:  Vec::new(),
      family: HashMap::new(),
      ps:     HashMap::new(),
      full:   HashMap::new(),
    };
    for (slot, font) in fonts.iter().enumerate() {
      map
        .family
        .entry(name_key(&font.family))
        .or_default()
        .push(slot);
      map
        .ps
        .entry(name_key(&font.postscript_name))
        .or_default()
        .push(slot);
      map
        .full
        .entry(name_key(&font.full_name))
        .or_default()
        .push(slot);
    }
    map.fonts = fonts;
    map
  }

  fn group(
    &self,
    names: &HashMap<String, Vec<usize>>,
    key: &str,
  ) -> Vec<&Descriptor> {
    names
      .get(key)
      .map(|slots| slots.iter().map(|&slot| &self.fonts[slot]).collect())
      .unwrap_or_default()
  }

  /// Kitty's `weight_range_for_family`: the medium and bold weights a family
  /// names by style, when its faces span at least two weights.
  fn weight_range(&self, family: &str) -> Option<(i32, i32)> {
    let faces = self.group(&self.family, &name_key(family));
    let (mut medium, mut bold) = (None, None);
    let mut weights: Vec<i32> = Vec::new();
    for face in faces {
      if !weights.contains(&face.weight) {
        weights.push(face.weight);
      }
      let Some(first) = face.style.split_whitespace().next() else {
        continue;
      };
      match first.to_lowercase().as_str() {
        "semibold" => bold = Some(face.weight),
        "bold" if bold.is_none() => bold = Some(face.weight),
        "regular" => medium = Some(face.weight),
        "medium" if medium.is_none() => medium = Some(face.weight),
        _ => {},
      }
    }
    if weights.len() < 2 {
      return None;
    }
    medium.zip(bold)
  }

  /// Kitty's `FCScorer.sorted_candidates`: a stable sort on weight and slant
  /// distance, then monospace, then width.
  fn sorted<'fonts>(
    &self,
    mut candidates: Vec<&'fonts Descriptor>,
    bold: bool,
    italic: bool,
  ) -> Vec<&'fonts Descriptor> {
    let single_family = candidates.first().is_some_and(|first| {
      candidates.iter().all(|font| font.family == first.family)
    });
    let range = candidates
      .first()
      .filter(|_| single_family)
      .and_then(|first| self.weight_range(&first.family))
      .filter(|&(medium, _)| medium < 100);
    let target = match (range, bold) {
      (Some((_, heavy)), true) => heavy,
      (Some((medium, _)), false) => medium,
      (None, true) => WEIGHT_SCORED_BOLD,
      (None, false) => WEIGHT_REGULAR,
    };
    let slant = if italic { SLANT_ITALIC } else { SLANT_ROMAN };
    let score = |font: &Descriptor| {
      let style = f64::from((target - font.weight).abs()) / 1000.0
        + f64::from((slant - font.slant).abs()) / 110.0;
      let mono = i32::from(font.spacing != SPACING_MONO);
      (style, mono, (font.width - WIDTH_NORMAL).abs())
    };
    candidates.sort_by(|left, right| {
      let (lhs, rhs) = (score(left), score(right));
      lhs
        .0
        .total_cmp(&rhs.0)
        .then(lhs.1.cmp(&rhs.1))
        .then(lhs.2.cmp(&rhs.2))
    });
    candidates
  }

  /// Kitty's `find_best_match` for a family name.
  fn best_match(
    &self,
    fontconfig: &Fontconfig,
    family: &str,
    bold: bool,
    italic: bool,
    ignore: Option<&Descriptor>,
  ) -> Option<Descriptor> {
    let key = name_key(family);
    for (names, full) in
      [(&self.ps, false), (&self.full, true), (&self.family, false)]
    {
      let candidates = self.group(names, &key);
      let Some(first) = candidates.first() else {
        continue;
      };
      if full && first.family == first.full_name {
        continue;
      }
      let found = self
        .sorted(candidates, bold, italic)
        .into_iter()
        .find(|&font| ignore != Some(font));
      if found.is_some() {
        return found.cloned();
      }
    }

    let mono = fc_match(fontconfig, family, false, false, Some(SPACING_MONO));
    let dual = fc_match(fontconfig, family, false, false, Some(SPACING_DUAL));
    let any = fc_match(fontconfig, family, false, false, None);
    let tries = if any == dual {
      [dual, mono]
    } else {
      [mono, dual]
    };
    for possibility in tries.into_iter().flatten() {
      for (value, names) in [
        (&possibility.postscript_name, &self.ps),
        (&possibility.full_name, &self.full),
        (&possibility.family, &self.family),
      ] {
        if value.is_empty() {
          continue;
        }
        let mut candidates = self.group(names, &name_key(value));
        if candidates.len() == 1 {
          let siblings =
            self.group(&self.family, &name_key(&candidates[0].family));
          if siblings.len() > 1 {
            candidates = siblings;
          }
        }
        if !candidates.is_empty() {
          return self
            .sorted(candidates, bold, italic)
            .into_iter()
            .next()
            .cloned();
        }
      }
    }
    fc_match(fontconfig, "monospace", bold, italic, Some(SPACING_MONO))
  }
}

/// Kitty's `fc_match`: fontconfig's own choice for `family` and style, with
/// `monospace` appended as a fallback family when a spacing is requested.
fn fc_match(
  fontconfig: &Fontconfig,
  family: &str,
  bold: bool,
  italic: bool,
  spacing: Option<i32>,
) -> Option<Descriptor> {
  let mut pattern = Pattern::new(fontconfig).ok()?;
  if !family.is_empty() {
    pattern
      .add_string(FC_FAMILY, &CString::new(family).ok()?)
      .ok()?;
  }
  if let Some(value) = spacing {
    pattern.add_string(FC_FAMILY, c"monospace").ok()?;
    pattern.add_integer(FC_SPACING, value).ok()?;
  }
  add_scalable(&mut pattern);
  if bold {
    pattern.add_integer(FC_WEIGHT, WEIGHT_BOLD).ok()?;
  }
  if italic {
    pattern.add_integer(FC_SLANT, SLANT_ITALIC).ok()?;
  }
  pattern
    .font_match()
    .ok()
    .map(|matched| Descriptor::from_pattern(&matched))
}

#[expect(
  unsafe_code,
  reason = "the fontconfig crate wraps no boolean pattern setter"
)]
fn add_scalable(pattern: &mut Pattern) {
  // SAFETY: the pattern is live and owned by the caller, and the object names
  // are NUL-terminated.
  unsafe {
    fc_sys::FcPatternAddBool(pattern.as_mut_ptr(), FC_OUTLINE.as_ptr(), 1);
    fc_sys::FcPatternAddBool(pattern.as_mut_ptr(), FC_SCALABLE.as_ptr(), 1);
  }
}

/// Kitty's `get_font_files` for name-only font settings: regular, bold, italic
/// and bold-italic, in that order. `styled` holds explicit family names for
/// the last three, `None` deriving them from the regular face's family.
pub(super) fn choose_faces(
  fontconfig: &Fontconfig,
  family: &str,
  styled: [Option<&str>; 3],
) -> Option<[Choice; 4]> {
  let map = FontMap::new(fontconfig);
  let medium_family = if family == "auto" {
    "monospace"
  } else {
    family
  };
  let medium = map.best_match(fontconfig, medium_family, false, false, None)?;
  let pick = |slot: usize, bold: bool, italic: bool| {
    let name = styled[slot - 1]
      .filter(|name| *name != "auto")
      .unwrap_or(&medium.family);
    let font = map.best_match(fontconfig, name, bold, italic, Some(&medium))?;
    let synthetic_italic = italic
      && font.slant == SLANT_ROMAN
      && fc_match(
        fontconfig,
        &font.family,
        bold,
        italic,
        font.is_monospace().then_some(SPACING_MONO),
      )
      .is_some_and(|matched| matched.synthetic_slant);
    Some(choice(&font, synthetic_italic))
  };
  Some([
    choice(&medium, false),
    pick(1, true, false)?,
    pick(2, false, true)?,
    pick(3, true, true)?,
  ])
}

fn choice(font: &Descriptor, synthetic_italic: bool) -> Choice {
  Choice {
    path: PathBuf::from(&font.path),
    index: u32::try_from(font.index).unwrap_or(0),
    synthetic_italic,
  }
}

/// Kitty's `create_fallback_face` match for a code point the cell's face lacks:
/// the monospace alias in the cell's weight and slant, covering `c`.
pub(super) fn fallback(
  fontconfig: &Fontconfig,
  c: char,
  bold: bool,
  italic: bool,
) -> Option<Choice> {
  let mut charset = CharSet::new(fontconfig).ok()?;
  charset.add_char(c).ok()?;
  let mut pattern = Pattern::new(fontconfig).ok()?;
  pattern.add_string(FC_FAMILY, c"monospace").ok()?;
  if bold {
    pattern.add_integer(FC_WEIGHT, WEIGHT_BOLD).ok()?;
  }
  if italic {
    pattern.add_integer(FC_SLANT, SLANT_ITALIC).ok()?;
  }
  pattern.add_charset(charset).ok()?;
  let font = Descriptor::from_pattern(&pattern.font_match().ok()?);
  Some(choice(&font, font.synthetic_slant))
}
