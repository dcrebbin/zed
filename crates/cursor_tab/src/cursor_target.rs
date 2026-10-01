use edit_prediction_types::PredictedCursorPosition;
use language::{BufferSnapshot, Point, PointUtf16};
use std::ops::Range;

use crate::{response::CursorPredictionTarget, stream::CursorTabStream};

const CURSOR_TARGET_SEARCH_RADIUS: u32 = 32;

pub(crate) fn cursor_target_from_stream(
    stream: &CursorTabStream,
) -> Option<&CursorPredictionTarget> {
    stream.cursor_prediction_target.as_ref().or_else(|| {
        stream
            .edits
            .iter()
            .rev()
            .find_map(|edit| edit.cursor_prediction_target.as_ref())
    })
}

pub(crate) fn map_cursor_target(
    snapshot: &BufferSnapshot,
    prepared_edits: &[(Range<PointUtf16>, String)],
    current_file_path: &str,
    target: &CursorPredictionTarget,
) -> Option<PredictedCursorPosition> {
    if let Some(position) = prepared_edits.iter().find_map(|(range, text)| {
        cursor_target_offset(range.start.row, text, current_file_path, target)
            .map(|offset| PredictedCursorPosition::new(snapshot.anchor_before(range.start), offset))
    }) {
        return Some(position);
    }

    predicted_cursor_in_snapshot(snapshot, current_file_path, target, |row| {
        prepared_edits.iter().any(|(range, _)| {
            row >= range.start.row
                && (row < range.end.row || (row == range.end.row && range.end.column > 0))
        })
    })
}

pub(crate) fn predicted_cursor_in_snapshot(
    snapshot: &BufferSnapshot,
    current_file_path: &str,
    target: &CursorPredictionTarget,
    skip_row: impl Fn(u32) -> bool,
) -> Option<PredictedCursorPosition> {
    if target.relative_path != current_file_path || target.line_number_one_indexed <= 0 {
        return None;
    }
    let expected_lines = target.expected_content.lines().collect::<Vec<_>>();
    if expected_lines.is_empty() {
        return None;
    }
    let target_row = u32::try_from(target.line_number_one_indexed - 1).ok()?;
    let max_row = snapshot.max_point().row;
    let search_start = target_row.saturating_sub(CURSOR_TARGET_SEARCH_RADIUS);
    let search_end = target_row
        .saturating_add(CURSOR_TARGET_SEARCH_RADIUS)
        .min(max_row);

    let mut best: Option<(u32, Point)> = None;
    for row in search_start..=search_end {
        if skip_row(row) {
            continue;
        }
        let Some(point) = snapshot_match_at_row(snapshot, row, &expected_lines) else {
            continue;
        };
        let distance = row.abs_diff(target_row);
        if best.is_none_or(|(best_distance, _)| distance < best_distance) {
            best = Some((distance, point));
        }
    }
    best.map(|(_, point)| PredictedCursorPosition::at_anchor(snapshot.anchor_before(point)))
}

fn cursor_target_offset(
    replacement_start_row: u32,
    replacement_text: &str,
    current_file_path: &str,
    target: &CursorPredictionTarget,
) -> Option<usize> {
    if target.relative_path != current_file_path {
        return None;
    }

    let expected_lines = target.expected_content.lines().collect::<Vec<_>>();
    if expected_lines.is_empty() {
        return None;
    }

    let replacement_lines = replacement_text.split('\n').collect::<Vec<_>>();
    let relative_row = target
        .line_number_one_indexed
        .checked_sub(1)
        .and_then(|target_row| u32::try_from(target_row).ok())
        .and_then(|target_row| target_row.checked_sub(replacement_start_row))
        .and_then(|relative_row| usize::try_from(relative_row).ok());
    if let Some(relative_row) = relative_row
        && let Some(offset) = offset_of_expected_lines(
            replacement_text,
            &replacement_lines,
            relative_row,
            &expected_lines,
        )
    {
        return Some(offset);
    }

    (0..replacement_lines.len()).find_map(|relative_row| {
        offset_of_expected_lines(
            replacement_text,
            &replacement_lines,
            relative_row,
            &expected_lines,
        )
    })
}

fn offset_of_expected_lines(
    replacement_text: &str,
    replacement_lines: &[&str],
    relative_row: usize,
    expected_lines: &[&str],
) -> Option<usize> {
    let matched_lines = replacement_lines.get(relative_row..)?;
    if matched_lines.len() < expected_lines.len()
        || !matched_lines
            .iter()
            .zip(expected_lines)
            .all(|(actual, expected)| actual.trim() == expected.trim())
    {
        return None;
    }

    let last_index = relative_row + expected_lines.len() - 1;
    let last_actual = replacement_lines.get(last_index)?;
    let last_expected = expected_lines.last()?.trim();
    let column = last_actual.find(last_expected)? + last_expected.len();
    let line_start = replacement_text
        .split_inclusive('\n')
        .take(last_index)
        .map(str::len)
        .sum::<usize>();
    Some(line_start + column)
}

fn snapshot_match_at_row(
    snapshot: &BufferSnapshot,
    start_row: u32,
    expected_lines: &[&str],
) -> Option<Point> {
    let max_row = snapshot.max_point().row;
    if start_row > max_row {
        return None;
    }
    let end_row = start_row
        .saturating_add(u32::try_from(expected_lines.len().saturating_sub(1)).ok()?)
        .min(max_row);
    let actual_text = snapshot
        .text_for_range(Point::new(start_row, 0)..Point::new(end_row, snapshot.line_len(end_row)))
        .collect::<String>();
    let actual_lines = actual_text.lines().collect::<Vec<_>>();
    if actual_lines.len() < expected_lines.len()
        || !actual_lines
            .iter()
            .zip(expected_lines)
            .all(|(actual, expected)| actual.trim() == expected.trim())
    {
        return None;
    }

    let last_expected = expected_lines.last()?.trim();
    let last_row = start_row
        .saturating_add(u32::try_from(expected_lines.len().saturating_sub(1)).unwrap_or(u32::MAX));
    let last_actual = actual_lines.last()?;
    let column = last_actual
        .find(last_expected)
        .map(|index| u32::try_from(index + last_expected.len()).unwrap_or(u32::MAX))
        .unwrap_or(0)
        .min(snapshot.line_len(last_row.min(max_row)));
    Some(Point::new(last_row.min(max_row), column))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_cursor_target_to_offset_inside_replacement() {
        let replacement =
            "     musicVideo: {},\n   }, \n  {\n    artists: [\"\"],\n    address: \"\",";
        let target = CursorPredictionTarget {
            relative_path: "src/app/common/locations.ts".into(),
            line_number_one_indexed: 30,
            expected_content: "artists: [\"\"],\naddress: \"\",".into(),
            should_retrigger_cpp: true,
        };

        assert_eq!(
            cursor_target_offset(26, replacement, "src/app/common/locations.ts", &target,),
            Some(replacement.len())
        );
        assert_eq!(
            cursor_target_offset(26, replacement, "other.ts", &target),
            None
        );
    }

    #[test]
    fn maps_cursor_target_inside_replacement_even_when_line_number_does_not_align() {
        let replacement =
            "     musicVideo: {},\n   }, \n  {\n    artists: [\"\"],\n    address: \"\",";
        let target = CursorPredictionTarget {
            relative_path: "src/app/common/locations.ts".into(),
            line_number_one_indexed: 18,
            expected_content: "artists: [\"\"],\naddress: \"\",".into(),
            should_retrigger_cpp: false,
        };

        assert_eq!(
            cursor_target_offset(27, replacement, "src/app/common/locations.ts", &target),
            Some(replacement.len())
        );
    }

    #[test]
    fn ignores_cursor_target_when_expected_content_does_not_match() {
        let replacement = "    artists: [\"The National\"],\n    address: \"Brooklyn\",";
        let target = CursorPredictionTarget {
            relative_path: "src/app/common/locations.ts".into(),
            line_number_one_indexed: 30,
            expected_content: "artists: [\"\"],\naddress: \"\",".into(),
            should_retrigger_cpp: true,
        };

        assert_eq!(
            cursor_target_offset(29, replacement, "src/app/common/locations.ts", &target),
            None
        );
    }
}
