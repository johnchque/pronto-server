//! A habit's check-ins in its file: a `## Log` section at the end of the
//! body, one line per day, oldest first:
//!
//! ```markdown
//! ## Log
//! - 2026-12-12 done 35: walked by the river
//! - 2026-12-13 skipped: sick
//! - 2026-12-14 done
//! ```
//!
//! `done` or `skipped`, then an optional amount, then an optional note after
//! `: `. Apps write it; people can edit it in Obsidian.

use jiff::civil::Date;

/// The heading that starts the log.
pub const HEADING: &str = "## Log";

/// One day of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub day: Date,
    pub done: bool,
    pub amount: Option<u32>,
    pub note: Option<String>,
}

impl Entry {
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim().strip_prefix("- ")?.trim();
        let (head, note) = match line.split_once(": ") {
            Some((head, note)) => (head, Some(note.trim().to_owned()).filter(|n| !n.is_empty())),
            None => (line.strip_suffix(':').unwrap_or(line), None),
        };
        let mut words = head.split_whitespace();
        let day = words.next()?.parse().ok()?;
        let done = match words.next()? {
            "done" => true,
            "skipped" => false,
            _ => return None,
        };
        let amount = match words.next() {
            Some(n) => Some(n.parse().ok()?),
            None => None,
        };
        if words.next().is_some() {
            return None;
        }
        Some(Self { day, done, amount, note })
    }

    fn write(&self) -> String {
        let mut line = format!("- {} {}", self.day, if self.done { "done" } else { "skipped" });
        if let Some(amount) = self.amount {
            line.push_str(&format!(" {amount}"));
        }
        if let Some(note) = &self.note {
            // One line per day.
            line.push_str(": ");
            line.push_str(&note.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        line
    }
}

/// Split `body` into the rest of the body and its log. The log is the last
/// `## Log` section, up to the next heading of the same or a higher level.
/// If a line in it can't be read, the body is left whole (nothing is lost)
/// and the error names the line.
pub fn split(body: &str) -> Result<(String, Vec<Entry>), String> {
    let lines: Vec<&str> = body.lines().collect();
    let Some(start) = lines.iter().rposition(|l| l.trim_end() == HEADING) else {
        return Ok((body.to_owned(), Vec::new()));
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.starts_with("# ") || l.starts_with("## "))
        .map_or(lines.len(), |i| start + 1 + i);
    let mut entries = Vec::new();
    for line in &lines[start + 1..end] {
        if line.trim().is_empty() {
            continue;
        }
        entries.push(Entry::parse(line).ok_or_else(|| format!("can't read the log line {:?}", line.trim()))?);
    }
    entries.sort_by_key(|e| e.day);
    let mut rest: Vec<&str> = lines[..start].to_vec();
    rest.extend_from_slice(&lines[end..]);
    while rest.last().is_some_and(|l| l.trim().is_empty()) {
        rest.pop();
    }
    let mut rest = rest.join("\n");
    if !rest.is_empty() {
        rest.push('\n');
    }
    Ok((rest, entries))
}

/// `body` with `entries` as its log at the end (`body` unchanged if none).
pub fn join(body: &str, entries: &[Entry]) -> String {
    if entries.is_empty() {
        return body.to_owned();
    }
    let mut out = body.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(HEADING);
    out.push('\n');
    for e in entries {
        out.push_str(&e.write());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_the_log() {
        let body = "Walk after lunch.\n\n## Log\n- 2026-12-13 skipped: sick\n- 2026-12-12 done 35: by the river: nice\n- 2026-12-14 done\n";
        let (rest, entries) = split(body).unwrap();
        assert_eq!(rest, "Walk after lunch.\n");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].amount, Some(35));
        assert_eq!(entries[0].note.as_deref(), Some("by the river: nice"));
        assert_eq!(entries[1].note.as_deref(), Some("sick"));
        let again = join(&rest, &entries);
        assert_eq!(split(&again).unwrap(), (rest.clone(), entries.clone()));
        assert!(again.ends_with(
            "## Log\n- 2026-12-12 done 35: by the river: nice\n- 2026-12-13 skipped: sick\n- 2026-12-14 done\n"
        ));
    }

    #[test]
    fn keeps_other_sections_and_refuses_bad_lines() {
        let (rest, entries) = split("## Log\n- 2026-12-12 done\n\n## Ideas\nMore water.\n").unwrap();
        assert_eq!((rest.as_str(), entries.len()), ("## Ideas\nMore water.\n", 1));
        assert!(split("## Log\n- yesterday done\n").is_err());
        assert!(split("## Log\n- 2026-12-12 finished\n").is_err());
        assert_eq!(split("No log here.\n").unwrap(), ("No log here.\n".to_owned(), vec![]));
        assert_eq!(join("Notes\n", &[]), "Notes\n");
    }
}
