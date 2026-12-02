//! Titles ⇄ file and folder names.
//!
//! The title of a task, event or note is its file name, like in Obsidian.
//! Characters that file systems or Obsidian links can't handle are replaced;
//! in that case the real title is also stored in the `title` property.
//!
//! Project folders are different: they get a [`slug`] once, when created, and
//! keep it when the project is renamed. The title lives in `_project.md`.

/// Characters not allowed in file names on common platforms, plus the ones
/// Obsidian reserves for links (`# ^ [ ] |`).
const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|', '#', '^', '[', ']'];

/// Longest stem we write, in bytes. Leaves room for ` (99).md` and a temp
/// prefix within the common 255-byte file name limit.
const MAX_STEM_BYTES: usize = 200;

/// The file stem (name without `.md`) to use for `title`.
pub fn file_stem(title: &str) -> String {
    let replaced: String = title
        .chars()
        .map(|c| if FORBIDDEN.contains(&c) || c.is_control() { ' ' } else { c })
        .collect();
    let mut stem = replaced.split_whitespace().collect::<Vec<_>>().join(" ");

    if stem.len() > MAX_STEM_BYTES {
        let mut cut = MAX_STEM_BYTES;
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        stem.truncate(cut);
    }
    // Leading dots would hide the file; trailing dots/spaces break on Windows.
    let stem = stem.trim_start_matches('.').trim_end_matches(['.', ' ']);
    if stem.is_empty() { "Untitled".to_owned() } else { stem.to_owned() }
}

/// Whether `title` must be stored in the `title` property because the file
/// name can't represent it exactly.
pub fn needs_title_property(title: &str) -> bool {
    file_stem(title) != title
}

/// Longest folder slug, in bytes.
const MAX_SLUG_BYTES: usize = 60;

/// A stable, readable folder name: `Trip to Lisbon!` → `trip-to-lisbon`,
/// `Café Ñandú` → `cafe-nandu`. Never empty.
pub fn slug(title: &str) -> String {
    let ascii = deunicode::deunicode(title).to_ascii_lowercase();
    let mut slug = String::with_capacity(ascii.len());
    for c in ascii.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(MAX_SLUG_BYTES);
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() { "project".to_owned() } else { slug.to_owned() }
}

/// `Title`, `Title (2)`, `Title (3)`, … for resolving name collisions.
pub fn numbered(stem: &str, n: u32) -> String {
    if n <= 1 { stem.to_owned() } else { format!("{stem} ({n})") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_normal_titles() {
        assert_eq!(file_stem("Call dentist"), "Call dentist");
        assert_eq!(file_stem("Café — ñandú 🦙"), "Café — ñandú 🦙");
        assert!(!needs_title_property("Call dentist"));
    }

    #[test]
    fn replaces_unsafe_characters() {
        assert_eq!(file_stem("Q4: plan / budget?"), "Q4 plan budget");
        assert_eq!(file_stem("Fix bug #12 [urgent]"), "Fix bug 12 urgent");
        assert_eq!(file_stem("..hidden."), "hidden");
        assert_eq!(file_stem("  "), "Untitled");
        assert_eq!(file_stem("///"), "Untitled");
        assert!(needs_title_property("Q4: plan"));
    }

    #[test]
    fn truncates_on_char_boundary() {
        let long = "ñ".repeat(300);
        let stem = file_stem(&long);
        assert!(stem.len() <= MAX_STEM_BYTES);
        assert!(stem.chars().all(|c| c == 'ñ'));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Trip to Lisbon!"), "trip-to-lisbon");
        assert_eq!(slug("  Q1: Goals / Budget  "), "q1-goals-budget");
        assert_eq!(slug("Café Ñandú"), "cafe-nandu");
        assert_eq!(slug("日本旅行"), "ri-ben-lv-xing");
        assert_eq!(slug("🦙🦙"), "llama-llama");
        assert_eq!(slug("!!!"), "project");
        assert!(slug(&"word ".repeat(50)).len() <= MAX_SLUG_BYTES);
        assert!(!slug(&"word ".repeat(50)).ends_with('-'));
    }

    #[test]
    fn numbering() {
        assert_eq!(numbered("Plan", 1), "Plan");
        assert_eq!(numbered("Plan", 2), "Plan (2)");
    }
}
