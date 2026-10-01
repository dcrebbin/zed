use anyhow::Result;
use edit_prediction_types::PredictedCursorPosition;
use language::{
    Anchor, Bias, BufferSnapshot, PointUtf16, TextBufferSnapshot, ToOffset, ToPointUtf16,
};
use std::{ops::Range, sync::Arc};

use crate::{
    cursor_target::{cursor_target_from_stream, map_cursor_target, predicted_cursor_in_snapshot},
    debug_log::write_cursor_tab_debug,
    multidiff::cursor_local_multidiff_edits,
    stream::CursorTabStream,
};

pub(crate) struct PreparedPrediction {
    pub edits: Arc<[(Range<Anchor>, Arc<str>)]>,
    pub cursor_position: Option<PredictedCursorPosition>,
    pub should_retrigger: bool,
}

pub(crate) fn prepare_prediction(
    mut stream: CursorTabStream,
    snapshot: &BufferSnapshot,
    cursor: PointUtf16,
    current_file_path: &str,
    generation: u64,
) -> Result<Option<PreparedPrediction>> {
    let contents = snapshot.text();
    let cursor_at_end = cursor == snapshot.max_point().to_point_utf16(snapshot);
    let current_line_prefix = snapshot
        .text_for_range(PointUtf16::new(cursor.row, 0)..cursor)
        .collect::<String>();
    let prepared_edits = prepared_edits_from_stream(
        &mut stream,
        snapshot,
        cursor,
        &current_line_prefix,
        &contents,
        cursor_at_end,
    )?;
    log::debug!(
        "Cursor Tab prepared edits: cursor={cursor:?}, current_line_prefix={current_line_prefix:?}, edits={prepared_edits:?}"
    );
    let cursor_target = cursor_target_from_stream(&stream);
    let should_retrigger = cursor_target.is_none_or(|target| target.should_retrigger_cpp);
    let mut cursor_position = cursor_target
        .and_then(|target| map_cursor_target(snapshot, &prepared_edits, current_file_path, target));
    log::debug!(
        "Cursor Tab cursor target mapping: target={:?}, edits={:?}, mapped={:?}",
        cursor_target.map(|target| target.debug_summary()),
        prepared_edits,
        cursor_position,
    );
    write_cursor_tab_debug(format_args!(
        "cursor target mapping: target={:?}, edits={prepared_edits:?}, mapped={cursor_position:?}",
        cursor_target.map(|target| target.debug_summary()),
    ));
    let edits = anchors_from_prepared_edits(snapshot, &prepared_edits);
    if edits.is_empty() {
        cursor_position = cursor_target
            .and_then(|target| {
                predicted_cursor_in_snapshot(snapshot, current_file_path, target, |_| false)
            })
            .filter(|position| position.anchor.to_point_utf16(snapshot) != cursor);
    }
    if edits.is_empty() && cursor_position.is_none() {
        log::debug!("Cursor Tab suppressed no-op: server replacement matches the request snapshot");
        write_cursor_tab_debug(format_args!(
            "suppressed no-op: generation={generation}, server replacement matches the request snapshot"
        ));
        return Ok(None);
    }
    Ok(Some(PreparedPrediction {
        edits,
        cursor_position,
        should_retrigger,
    }))
}

fn prepared_edits_from_stream(
    stream: &mut CursorTabStream,
    snapshot: &TextBufferSnapshot,
    cursor: PointUtf16,
    current_line_prefix: &str,
    contents: &str,
    cursor_at_end: bool,
) -> Result<Vec<(Range<PointUtf16>, String)>> {
    if stream.is_multidiff_model {
        let edits = cursor_local_multidiff_edits(stream, contents, cursor.to_offset(snapshot))?;
        // Cursor targets from later predictions describe a hypothetical document,
        // not the local edit being offered. Refresh after accepting that edit.
        if !edits.is_empty() {
            stream.cursor_prediction_target = None;
            for edit in &mut stream.edits {
                edit.cursor_prediction_target = None;
            }
        }
        return Ok(edits
            .into_iter()
            .map(|(range, text)| {
                (
                    range.start.to_point_utf16(snapshot)..range.end.to_point_utf16(snapshot),
                    text.to_string(),
                )
            })
            .collect());
    }
    let mut prepared = Vec::new();
    for edit in &mut stream.edits {
        edit.normalize_document_echo(contents, cursor_at_end);
        if edit.text.is_empty() && edit.range.is_none() && edit.suggestion_start_line.is_none() {
            continue;
        }

        let (replacement_range, replacement_text) =
            edit.replacement(cursor, current_line_prefix)?;
        let start = snapshot.clip_point_utf16(replacement_range.start, Bias::Left);
        let end = snapshot.clip_point_utf16(replacement_range.end, Bias::Right);
        let existing_text = snapshot.text_for_range(start..end).collect::<String>();
        let at_cursor = start <= cursor && cursor <= end;
        let (replacement_range, replacement_text) = if at_cursor {
            minimize_replacement(start..end, cursor, &existing_text, replacement_text)
        } else {
            (start..end, replacement_text)
        };
        if replacement_range.is_empty() && replacement_text.is_empty() {
            continue;
        }
        if contains_only_line_breaks_and_indentation(replacement_text) {
            continue;
        }
        if at_cursor && repeats_current_line(replacement_text, current_line_prefix) {
            continue;
        }
        prepared.push((replacement_range, replacement_text.to_owned()));
    }
    prepared.sort_by_key(|(range, _)| {
        (
            range.start.row,
            range.start.column,
            range.end.row,
            range.end.column,
        )
    });
    Ok(prepared)
}

fn anchors_from_prepared_edits(
    snapshot: &TextBufferSnapshot,
    prepared_edits: &[(Range<PointUtf16>, String)],
) -> Arc<[(Range<Anchor>, Arc<str>)]> {
    prepared_edits
        .iter()
        .flat_map(|(replacement_range, replacement_text)| {
            let start_offset = replacement_range.start.to_offset(snapshot);
            let existing_text = snapshot
                .text_for_range(replacement_range.clone())
                .collect::<String>();
            log::debug!(
                "Cursor Tab replacement diff: range={replacement_range:?}\n{}",
                language::unified_diff(&existing_text, replacement_text),
            );
            // The server sends rewrite windows containing unchanged neighbors. Keep
            // those neighbors anchored in place instead of replacing the whole window.
            language::text_diff(&existing_text, replacement_text)
                .into_iter()
                .map(move |(range, text)| {
                    let start = start_offset + range.start;
                    let end = start_offset + range.end;
                    let edit_range = if range.is_empty() {
                        let anchor = snapshot.anchor_after(start);
                        anchor..anchor
                    } else {
                        snapshot.anchor_before(start)..snapshot.anchor_after(end)
                    };
                    (edit_range, text)
                })
        })
        .collect()
}

fn minimize_replacement<'a>(
    range: Range<PointUtf16>,
    cursor: PointUtf16,
    existing_text: &str,
    replacement_text: &'a str,
) -> (Range<PointUtf16>, &'a str) {
    if range.end == cursor
        && !existing_text.is_empty()
        && let Some(suffix) = replacement_text.strip_prefix(existing_text)
    {
        return (cursor..cursor, suffix);
    }

    (range, replacement_text)
}

pub(crate) fn repeats_current_line(replacement_text: &str, current_line_prefix: &str) -> bool {
    if current_line_prefix.is_empty() {
        return false;
    }

    let mut lines = replacement_text
        .lines()
        .filter(|line| !line.trim().is_empty());
    let Some(first_line) = lines.next() else {
        return false;
    };
    first_line == current_line_prefix && lines.all(|line| line == current_line_prefix)
}

fn contains_only_line_breaks_and_indentation(text: &str) -> bool {
    (text.contains('\n') || text.contains('\r')) && text.chars().all(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        response::{CursorPredictionTarget, RangeToReplace},
        stream::CursorTabCompletion,
    };
    use anyhow::Context as _;

    #[test]
    fn accepting_bracket_does_not_accept_later_rewrites_or_deletion() -> Result<()> {
        let prefix = "// unchanged\n".repeat(15);
        let fields = "  artists: [\"\"],\n".to_owned() + &"    field: {},\n".repeat(9);
        let suffix = "  {\n".to_owned() + &"    contributor: [\"復古 🎵\"],\n".repeat(20);
        let original = format!("{prefix}{fields}  }},\n{suffix}");
        let mut stream = CursorTabStream {
            is_multidiff_model: true,
            edits: [
                (26, 26, "  }, ]"),
                (16, 16, "  [artists: [\"\"],"),
                (27, 27, "  [{"),
                (28, 47, ""),
            ]
            .into_iter()
            .map(|(start_line, end_line, text)| CursorTabCompletion {
                range: Some(RangeToReplace {
                    start_line,
                    end_line,
                    ..Default::default()
                }),
                text: text.into(),
                ..Default::default()
            })
            .collect(),
            cursor_prediction_target: Some(CursorPredictionTarget {
                relative_path: "main.js".into(),
                line_number_one_indexed: 27,
                should_retrigger_cpp: false,
                ..Default::default()
            }),
        };
        let mut buffer = language::TextBuffer::new(
            Default::default(),
            language::BufferId::new(1)?,
            original.clone(),
        );
        let prepared = prepared_edits_from_stream(
            &mut stream,
            buffer.snapshot(),
            PointUtf16::new(25, 4),
            "  },",
            &original,
            false,
        )?;
        let edits = anchors_from_prepared_edits(buffer.snapshot(), &prepared);
        let (range, text) = edits.first().context("missing bracket insertion")?;
        assert_eq!(edits.len(), 1);
        assert_eq!(
            range.start.to_offset(buffer.snapshot()),
            range.end.to_offset(buffer.snapshot())
        );
        assert_eq!(text.as_ref(), " ]");
        buffer.edit(edits.iter().cloned());
        assert_eq!(
            buffer.snapshot().text(),
            format!("{prefix}{fields}  }}, ]\n{suffix}")
        );
        Ok(())
    }

    #[test]
    fn bracket_repairs_in_large_files_preserve_unchanged_objects() -> Result<()> {
        let prefix = "// preceding line\n".repeat(5_000);
        let suffix = "\n  { name: \"another object\" },".repeat(5_000);
        let fields = "    artists: [\"Zpecial\"],\n    name: \"復古 🎵\",\n    contributors: { song: {}, musicVideo: {} },";
        let neighbor = "  {\n    artists: [\"Zpecial\"],\n    name: \"復古 🎵\",\n  },";
        let original_window = format!("{fields}\n{neighbor}");
        let replacement = format!("  {{\n{fields}\n  }},\n{neighbor}");
        let original = format!("{prefix}{original_window}{suffix}");
        let mut buffer =
            language::TextBuffer::new(Default::default(), language::BufferId::new(1)?, original);
        let snapshot = buffer.snapshot();
        let start = prefix.len().to_point_utf16(snapshot);
        let end = (prefix.len() + original_window.len()).to_point_utf16(snapshot);
        let edits = anchors_from_prepared_edits(snapshot, &[(start..end, replacement.clone())]);

        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|(range, _)| range.start == range.end));
        assert!(
            edits
                .iter()
                .all(|(_, text)| !text.contains("artists") && !text.contains("name"))
        );
        buffer.edit(edits.iter().cloned());
        assert_eq!(
            buffer.snapshot().text(),
            format!("{prefix}{replacement}{suffix}")
        );
        Ok(())
    }

    #[test]
    fn server_deletion_does_not_copy_unchanged_neighbor() -> Result<()> {
        let removed =
            "image: \"placeholder\",\ncontributors: {\n  song: {},\n  musicVideo: {},\n}, \n";
        let neighbor = "  {\n    artists: [\"Zpecial\"],\n    address: \"Hong Kong\",\n    coordinates: [22.313329, 114.168362],\n    name: \"復古\",";
        let mut buffer = language::TextBuffer::new(
            Default::default(),
            language::BufferId::new(1)?,
            format!("{removed}{neighbor}"),
        );
        let snapshot = buffer.snapshot();
        let range = PointUtf16::new(0, 0)..snapshot.max_point().to_point_utf16(snapshot);
        let edits = anchors_from_prepared_edits(snapshot, &[(range, neighbor.into())]);

        assert_eq!(edits.len(), 1);
        let (range, text) = edits.first().context("missing deletion")?;
        assert_eq!(
            range.start.to_offset(snapshot)..range.end.to_offset(snapshot),
            0..removed.len()
        );
        assert!(text.is_empty());
        buffer.edit(edits.iter().cloned());
        assert_eq!(buffer.snapshot().text(), neighbor);
        Ok(())
    }

    #[test]
    fn unchanged_rewrite_window_has_no_edits() -> Result<()> {
        let original = "  { name: \"復古 🎵\" },";
        let buffer =
            language::TextBuffer::new(Default::default(), language::BufferId::new(1)?, original);
        let snapshot = buffer.snapshot();
        let range = PointUtf16::new(0, 0)..snapshot.max_point().to_point_utf16(snapshot);
        assert!(anchors_from_prepared_edits(snapshot, &[(range, original.into())]).is_empty());
        Ok(())
    }

    #[test]
    fn explicit_replacement_of_typed_prefix_is_minimized_to_suffix_insertion() {
        let cursor = PointUtf16::new(3, 10);
        let (range, text) = minimize_replacement(
            PointUtf16::new(3, 0)..cursor,
            cursor,
            "console.lo",
            "console.log(\"hello world\");",
        );

        assert_eq!(range, cursor..cursor);
        assert_eq!(text, "g(\"hello world\");");
    }

    #[test]
    fn exact_replacement_is_minimized_to_empty_insertion() {
        let cursor = PointUtf16::new(3, 10);
        let (range, text) = minimize_replacement(
            PointUtf16::new(3, 0)..cursor,
            cursor,
            "console.lo",
            "console.lo",
        );

        assert_eq!(range, cursor..cursor);
        assert!(text.is_empty());
    }

    #[test]
    fn replacement_past_cursor_is_not_minimized() {
        let cursor = PointUtf16::new(3, 10);
        let range = PointUtf16::new(3, 0)..PointUtf16::new(3, 12);
        let (minimized_range, text) = minimize_replacement(
            range.clone(),
            cursor,
            "console.load",
            "console.log(\"hello world\");",
        );

        assert_eq!(minimized_range, range);
        assert_eq!(text, "console.log(\"hello world\");");
    }

    #[test]
    fn repeated_current_line_is_not_a_completion() {
        let current_line = "get_data(\"https://example.com/posts\");";

        assert!(repeats_current_line(
            &format!("\n{current_line}\n{current_line}\n{current_line}"),
            current_line,
        ));
        assert!(!repeats_current_line(
            &format!("\n{current_line}\nconsole.log(\"done\");"),
            current_line,
        ));
    }

    #[test]
    fn line_breaks_and_indentation_are_not_a_completion() {
        assert!(contains_only_line_breaks_and_indentation("\n\n    \n\t"));
        assert!(contains_only_line_breaks_and_indentation("\r\n  \r\n"));
        assert!(!contains_only_line_breaks_and_indentation("    "));
        assert!(!contains_only_line_breaks_and_indentation("\nvalue"));
    }
}
