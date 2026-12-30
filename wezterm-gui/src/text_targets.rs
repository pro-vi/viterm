//! A target is the value a command should receive and the cells it occupies.
//! A linked label need not spell the value. Wrapped text may occupy several
//! disjoint runs of cells, excluding the indentation on continuation rows.
use crate::selection::{SelectionCoordinate, SelectionRange};
use mlua::LuaSerdeExt;
use mux::pane::{LogicalLine, Pane};
use std::ops::Range;
use std::sync::Arc;
use termwiz::hyperlink::{Hyperlink, Rule};
use wezterm_term::StableRowIndex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextTarget {
    pub text: String,
    pub cells: Vec<(StableRowIndex, Range<usize>)>,
}

impl TextTarget {
    #[cfg(target_os = "macos")]
    pub(crate) fn visible_cells(
        &self,
        rows: Range<StableRowIndex>,
        cols: usize,
    ) -> Vec<(StableRowIndex, Range<usize>)> {
        self.cells
            .iter()
            .filter_map(|(row, span)| {
                let clipped = span.start..span.end.min(cols);
                (rows.contains(row) && !clipped.is_empty()).then_some((*row, clipped))
            })
            .collect()
    }

    pub fn columns(&self, row: StableRowIndex) -> Range<usize> {
        self.cells
            .iter()
            .find(|(y, _)| *y == row)
            .map_or(0..0, |(_, cols)| cols.clone())
    }

    pub fn range(&self) -> SelectionRange {
        let (top, first) = self.cells.first().unwrap();
        let (bottom, last) = self.cells.last().unwrap();
        SelectionRange {
            start: SelectionCoordinate::x_y(first.start, *top),
            end: SelectionCoordinate::x_y(last.end - 1, *bottom),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.cells.iter().any(|(row, span)| {
            let cols = other.columns(*row);
            span.start < cols.end && cols.start < span.end
        })
    }
}

struct Cell {
    bytes: Range<usize>,
    row: StableRowIndex,
    columns: Range<usize>,
    link: Option<Arc<Hyperlink>>,
}

// Byte offsets are local to this projection, never to the whole scrollback.
#[derive(Default)]
struct Text {
    value: String,
    cells: Vec<Cell>,
}

impl Text {
    fn line(line: &LogicalLine) -> Self {
        let mut s = Self::default();
        for (i, row) in line.physical_lines.iter().enumerate() {
            for cell in row.visible_cells() {
                let start = s.value.len();
                s.value.push_str(cell.str());
                s.cells.push(Cell {
                    bytes: start..s.value.len(),
                    row: line.first_row + i as StableRowIndex,
                    columns: cell.cell_index()..cell.cell_index() + cell.width().max(1),
                    link: cell
                        .attrs()
                        .hyperlink()
                        .filter(|h| !h.is_implicit())
                        .cloned(),
                });
            }
        }
        s
    }

    // One-based row and inclusive byte indices follow Lua's string.sub.
    // Accept only slices of consecutive rows and complete display cells.
    fn join(lines: &[Text], pieces: &[[usize; 3]]) -> Option<Self> {
        if pieces.len() < 2 || pieces.len() > lines.len() {
            return None;
        }
        let mut joined = Self::default();
        for (i, &[line, from, to]) in pieces.iter().enumerate() {
            if line != pieces[0][0].checked_add(i)? || from == 0 || from > to {
                return None;
            }
            let src = lines.get(line.checked_sub(1)?)?;
            let start = from - 1;
            let content = src.value.get(start..to)?;
            if (i > 0 && !src.value[..start].trim().is_empty())
                || (i + 1 < pieces.len() && !src.value[to..].trim().is_empty())
            {
                return None;
            }
            let cells = src.slice(start..to)?;
            let offset = joined.value.len();
            joined.value.push_str(content);
            for cell in cells {
                joined.cells.push(Cell {
                    bytes: offset + (cell.bytes.start - start)..offset + (cell.bytes.end - start),
                    row: cell.row,
                    columns: cell.columns.clone(),
                    link: cell.link.clone(),
                });
            }
        }
        Some(joined)
    }

    fn slice(&self, range: Range<usize>) -> Option<&[Cell]> {
        let first = self.cells.partition_point(|c| c.bytes.start < range.start);
        let last = self.cells.partition_point(|c| c.bytes.end <= range.end);
        let cells = self.cells.get(first..last)?;
        if cells.first()?.bytes.start != range.start || cells.last()?.bytes.end != range.end {
            return None;
        }
        Some(cells)
    }

    fn insert(out: &mut Vec<Arc<TextTarget>>, cells: &[Cell], value: &str) {
        if cells.is_empty() || value.is_empty() {
            return;
        }
        let mut rows: Vec<(StableRowIndex, Range<usize>)> = vec![];
        for cell in cells {
            match rows.last_mut() {
                Some((y, cols)) if *y == cell.row => cols.end = cell.columns.end,
                _ => rows.push((cell.row, cell.columns.clone())),
            }
        }
        let hit = TextTarget {
            text: value.to_owned(),
            cells: rows,
        };
        if !out.iter().any(|old| old.overlaps(&hit)) {
            out.push(Arc::new(hit));
        }
    }

    fn links(&self, rules: &[Rule], out: &mut Vec<Arc<TextTarget>>) {
        let mut i = 0;
        while i < self.cells.len() {
            let start = i;
            i += 1;
            let Some(link) = &self.cells[start].link else {
                continue;
            };
            while i < self.cells.len() && self.cells[i].link.as_ref() == Some(link) {
                i += 1;
            }
            // Don't turn a substring of a remote URI into a local path.
            let uri = link.uri();
            if let Some(m) = Rule::match_hyperlinks(uri, rules)
                .into_iter()
                .find(|m| m.range == (0..uri.len()))
            {
                Self::insert(out, &self.cells[start..i], m.link.uri());
            }
        }
    }

    fn matches(&self, rules: &[Rule], out: &mut Vec<Arc<TextTarget>>, joined: bool) {
        for m in Rule::match_hyperlinks(&self.value, rules) {
            let Some(cells) = self.slice(m.range) else {
                continue;
            };
            if cells.iter().any(|c| c.link.is_some()) {
                continue;
            }
            if joined && cells.first().map(|c| c.row) == cells.last().map(|c| c.row) {
                continue;
            }
            Self::insert(out, cells, m.link.uri());
        }
    }
}

fn spans(text: String, width: usize) -> Vec<Vec<[usize; 3]>> {
    config::run_immediate_with_lua_config(|lua| {
        let Some(lua) = lua else { return Ok(vec![]) };
        let value =
            config::lua::emit_sync_callback(&lua, ("text-target-spans".into(), (text, width)))?;
        match value {
            mlua::Value::Nil => Ok(vec![]),
            _ => Ok(lua.from_value(value)?),
        }
    })
    .unwrap_or_else(|_| {
        // The Lua error may contain terminal text.
        log::warn!("text-target-spans did not return a list of row slices");
        vec![]
    })
}

fn resolve(lines: &[Text], rules: &[Rule], groups: &[Vec<[usize; 3]>]) -> Vec<Arc<TextTarget>> {
    let mut out = vec![];
    for line in lines {
        line.links(rules, &mut out);
    }
    for group in groups {
        if let Some(joined) = Text::join(lines, group) {
            joined.matches(rules, &mut out, true);
        }
    }
    for line in lines {
        line.matches(rules, &mut out, false);
    }
    out
}

pub fn at(
    targets: &[Arc<TextTarget>],
    column: usize,
    row: StableRowIndex,
) -> Option<Arc<TextTarget>> {
    targets
        .iter()
        .find(|t| t.columns(row).contains(&column))
        .cloned()
}

pub fn visible(
    pane: &dyn Pane,
    rows: Range<StableRowIndex>,
    width: usize,
    rules: &[Rule],
) -> Vec<Arc<TextTarget>> {
    if rules.is_empty() {
        return vec![];
    }
    let lines: Vec<_> = pane
        .get_logical_lines(rows)
        .iter()
        .map(Text::line)
        .collect();
    let text = lines
        .iter()
        .map(|l| l.value.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    resolve(&lines, rules, &spans(text, width))
}

#[cfg(test)]
pub(crate) fn on_line(line: &LogicalLine, rules: &[Rule]) -> Vec<Arc<TextTarget>> {
    resolve(&[Text::line(line)], rules, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::cell::CellAttributes;
    use termwiz::surface::Line;

    fn row(y: StableRowIndex, text: &str) -> Text {
        let line = Line::from_text(text, &CellAttributes::default(), 0, None);
        Text::line(&LogicalLine {
            physical_lines: vec![line.clone()],
            logical: line,
            first_row: y,
        })
    }

    fn files() -> Vec<Rule> {
        vec![Rule::new(r"[a-z0-9./-]+\.jpg\b", "$0").unwrap()]
    }

    #[test]
    fn joined_name_owns_both_rows_but_not_the_indent_or_the_next_file() {
        let first = "图 /work/shot-0";
        let second = "   /work/faces.";
        let lines = [
            row(8, first),
            row(9, "   2.jpg"),
            row(10, second),
            row(11, "   jpg"),
        ];
        let groups = [
            vec![[1, "图 ".len() + 1, first.len()], [2, 4, 8]],
            vec![[3, 4, second.len()], [4, 4, 6]],
        ];
        let out = resolve(&lines, &files(), &groups);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "/work/shot-02.jpg");
        assert_eq!(out[0].cells, vec![(8, 3..15), (9, 3..8)]);
        assert_eq!(out[1].text, "/work/faces.jpg");
        assert_eq!(out[1].cells, vec![(10, 3..15), (11, 3..6)]);
        for (row, col, index) in [(8, 3, 0), (9, 7, 0), (10, 14, 1), (11, 3, 1)] {
            assert_eq!(at(&out, col, row).unwrap(), out[index]);
        }
        assert!(at(&out, 2, 9).is_none());
        assert!(at(&out, 6, 11).is_none());
        assert!(!out[0].columns(9).contains(&2));
        assert!(out[0].columns(10).is_empty());
        assert_eq!(out[0].range().end, SelectionCoordinate::x_y(7, 9));
    }

    #[test]
    fn a_link_selects_its_destination_and_a_remote_suffix_is_not_a_file() {
        let mut line = row(5, "label.jpg");
        for uri in ["file:///work/actual.jpg", "https://example.org/remote.jpg"] {
            let link = Arc::new(Hyperlink::new(uri));
            for c in &mut line.cells {
                c.link = Some(link.clone());
            }
            let rules = [Rule::new(r"(?:file://)?[a-z0-9./-]+\.jpg", "$0").unwrap()];
            let found = resolve(std::slice::from_ref(&line), &rules, &[]);
            if uri.starts_with("file:") {
                assert_eq!(found.len(), 1);
                assert_eq!(found[0].text, uri);
                assert_eq!(found[0].cells, vec![(5, 0..9)]);
            } else {
                assert!(found.is_empty());
            }
        }
    }

    #[test]
    fn invalid_slices_cannot_skip_visible_text_or_split_utf8() {
        let lines = [row(1, "图.jpg"), row(2, "  more.jpg"), row(3, " next.jpg")];
        for group in [
            [[0, 1, 7], [2, 3, 10]],
            [[1, 0, 7], [2, 3, 10]],
            [[1, 2, 7], [2, 3, 10]],
            [[1, 1, 8], [2, 3, 10]],
            [[1, 1, 6], [2, 3, 10]],
            [[1, 1, 7], [2, 4, 10]],
            [[1, 1, 7], [3, 2, 9]],
            [[1, 1, 7], [2, 6, 4]],
        ] {
            assert!(Text::join(&lines, &group).is_none());
        }
        assert_eq!(
            Text::join(&lines, &[[1, 1, 7], [2, 3, 10], [3, 2, 9]])
                .unwrap()
                .value,
            "图.jpgmore.jpgnext.jpg"
        );
    }

    #[test]
    fn starting_a_mouse_selection_discards_the_previous_value() {
        let hit = resolve(&[row(3, "a.jpg")], &files(), &[]).pop().unwrap();
        let mut sel = crate::selection::Selection {
            range: Some(hit.range()),
            target: Some(hit.clone()),
            ..Default::default()
        };
        sel.begin(SelectionCoordinate::x_y(0, 5));
        assert!(sel.target.is_none());
        sel.target = Some(hit);
        sel.clear();
        assert!(sel.target.is_none());
    }
}
