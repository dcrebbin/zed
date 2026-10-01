use anyhow::{Result, bail};
use language::{PointUtf16, Unclipped};
use std::{mem, ops::Range};

use crate::{
    connect::ConnectFrame,
    debug_log::write_cursor_tab_debug,
    response::{CursorPredictionTarget, RangeToReplace, StreamCppResponse},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CursorTabCompletion {
    pub text: String,
    pub range: Option<RangeToReplace>,
    pub suggestion_start_line: Option<i32>,
    pub cursor_prediction_target: Option<CursorPredictionTarget>,
    pub binding_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CursorTabStream {
    pub is_multidiff_model: bool,
    pub edits: Vec<CursorTabCompletion>,
    pub cursor_prediction_target: Option<CursorPredictionTarget>,
}

impl CursorTabCompletion {
    pub(crate) fn normalize_document_echo(&mut self, contents: &str, cursor_at_end: bool) {
        let has_reversed_range = self.range.is_some_and(|range| {
            (range.end_line, range.end_column) < (range.start_line, range.start_column)
        });
        if !cursor_at_end || contents.is_empty() || !has_reversed_range {
            return;
        }

        let echoed_suffix = std::iter::once(0)
            .chain(contents.match_indices('\n').map(|(index, _)| index + 1))
            .filter_map(|start| {
                let suffix = &contents[start..];
                (!suffix.is_empty() && self.text.starts_with(suffix)).then_some(suffix)
            })
            .next();
        let Some(echoed_suffix) = echoed_suffix else {
            return;
        };
        let remaining = &self.text[echoed_suffix.len()..];
        if remaining.trim().is_empty() || remaining.trim() == contents.trim() {
            self.text.clear();
        } else {
            self.text = remaining.to_owned();
        }
    }

    pub(crate) fn replacement<'a>(
        &'a self,
        cursor: PointUtf16,
        current_line_prefix: &str,
    ) -> Result<(Range<Unclipped<PointUtf16>>, &'a str)> {
        if let Some(range) = self.range {
            if range.start_line > 0 && range.end_line >= range.start_line {
                // Cursor's one-based, inclusive line ranges exclude the final newline.
                // Clipping the column to the line end preserves that separator.
                let start = PointUtf16::new(u32::try_from(range.start_line - 1)?, 0);
                let end = PointUtf16::new(u32::try_from(range.end_line - 1)?, u32::MAX);
                return Ok((Unclipped(start)..Unclipped(end), &self.text));
            }
            let start = PointUtf16::new(
                u32::try_from(range.start_line)?,
                u32::try_from(range.start_column)?,
            );
            let end = PointUtf16::new(
                u32::try_from(range.end_line)?,
                u32::try_from(range.end_column)?,
            );
            if end < start {
                if !current_line_prefix.is_empty()
                    && let Some(suffix) = self.text.strip_prefix(current_line_prefix)
                {
                    return Ok((Unclipped(cursor)..Unclipped(cursor), suffix));
                }
                return Ok((Unclipped(cursor)..Unclipped(cursor), &self.text));
            }
            return Ok((Unclipped(start)..Unclipped(end), &self.text));
        }

        if !current_line_prefix.is_empty()
            && let Some(suffix) = self.text.strip_prefix(current_line_prefix)
        {
            return Ok((Unclipped(cursor)..Unclipped(cursor), suffix));
        }

        if let Some(start_row) = self
            .suggestion_start_line
            .map(u32::try_from)
            .transpose()?
            .filter(|start_row| *start_row <= cursor.row)
        {
            return Ok((
                Unclipped(PointUtf16::new(start_row, 0))..Unclipped(cursor),
                &self.text,
            ));
        }

        Ok((Unclipped(cursor)..Unclipped(cursor), &self.text))
    }
}

#[derive(Default)]
pub(crate) struct StreamAccumulator {
    edits: Vec<CursorTabCompletion>,
    current: CursorTabCompletion,
    current_has_content: bool,
    cursor_prediction_target: Option<CursorPredictionTarget>,
    remove_leading_eol: bool,
    is_multidiff_model: Option<bool>,
    is_done: bool,
}

impl StreamAccumulator {
    /// Returns whether the stream is complete; frames after `done_stream` are ignored.
    pub(crate) fn push_frame(&mut self, frame: ConnectFrame) -> Result<bool> {
        if self.is_done {
            return Ok(true);
        }
        match frame {
            ConnectFrame::Message(message) => {
                log_response_frame(&message);
                self.is_done = self.apply(*message);
            }
            ConnectFrame::EndStream(trailer) => {
                log::debug!("Cursor Tab response trailer: {trailer}");
                if let Some(error) = trailer.get("error") {
                    bail!("Cursor Tab stream error: {error}");
                }
            }
        }
        Ok(self.is_done)
    }

    pub(crate) fn completed_edit_count(&self) -> usize {
        self.edits.len()
    }

    /// Multidiff edits are final once `done_edit` arrives, so they can be shown
    /// while the model is still generating later edits and the cursor target.
    /// Other models may send the replacement range after `done_edit`.
    pub(crate) fn partial(&self) -> Option<CursorTabStream> {
        (self.is_multidiff_model == Some(true) && !self.edits.is_empty()).then(|| CursorTabStream {
            is_multidiff_model: true,
            edits: self.edits.clone(),
            cursor_prediction_target: None,
        })
    }

    fn apply(&mut self, message: StreamCppResponse) -> bool {
        if let Some(model) = message.model_info {
            self.is_multidiff_model = Some(model.is_multidiff_model);
        }
        if message.begin_edit == Some(true) {
            self.finish_current();
        }
        if message.should_remove_leading_eol == Some(true) {
            self.remove_leading_eol = true;
        }
        if !message.text.is_empty() {
            self.current.text.push_str(&message.text);
            self.current_has_content = true;
        }
        if let Some(range) = message.range_to_replace {
            self.current.range = Some(range);
            self.current_has_content = true;
        }
        if let Some(start_line) = message.suggestion_start_line {
            self.current.suggestion_start_line = Some(start_line);
            self.current_has_content = true;
        }
        if let Some(target) = message.cursor_prediction_target {
            self.cursor_prediction_target = Some(target.clone());
            if self.current_has_content {
                self.current.cursor_prediction_target = Some(target);
            }
        }
        if let Some(binding_id) = message.binding_id {
            self.current.binding_id = Some(binding_id);
        }
        // Non-multidiff streams can send the replacement range after done_edit.
        if message.done_edit == Some(true) && self.is_multidiff_model != Some(false) {
            self.finish_current();
        }
        message.done_stream == Some(true)
    }

    fn finish_current(&mut self) {
        if self.current_has_content {
            if self.remove_leading_eol
                && let Some(stripped) = self.current.text.strip_prefix('\n')
            {
                self.current.text = stripped.to_owned();
            }
            self.remove_leading_eol = false;
            self.edits.push(mem::take(&mut self.current));
        } else {
            self.current = CursorTabCompletion::default();
        }
        self.current_has_content = false;
    }

    pub(crate) fn finish(mut self) -> CursorTabStream {
        self.finish_current();
        CursorTabStream {
            is_multidiff_model: self.is_multidiff_model == Some(true),
            edits: self.edits,
            cursor_prediction_target: self.cursor_prediction_target,
        }
    }
}

fn log_response_frame(message: &StreamCppResponse) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let range = message.range_to_replace.map(|range| range.debug_summary());
    let cursor_target = message
        .cursor_prediction_target
        .as_ref()
        .map(|target| target.debug_summary());
    let model_info = message.model_info.map(|model| {
        (
            model.is_fused_cursor_prediction_model,
            model.is_multidiff_model,
        )
    });
    log::debug!(
        "Cursor Tab response frame: text={:?}, suggestion_start_line={:?}, range={:?}, begin_edit={:?}, done_edit={:?}, done_stream={:?}, should_remove_leading_eol={:?}, binding_id={:?}, cursor_target={:?}, model_info={:?}",
        message.text,
        message.suggestion_start_line,
        range,
        message.begin_edit,
        message.done_edit,
        message.done_stream,
        message.should_remove_leading_eol,
        message.binding_id,
        cursor_target,
        model_info,
    );
    write_cursor_tab_debug(format_args!(
        "response frame: text={:?}, range={range:?}, begin_edit={:?}, done_edit={:?}, done_stream={:?}, should_remove_leading_eol={:?}, binding_id={:?}, cursor_target={cursor_target:?}",
        message.text,
        message.begin_edit,
        message.done_edit,
        message.done_stream,
        message.should_remove_leading_eol,
        message.binding_id,
    ));
}

#[cfg(test)]
pub(crate) fn accumulate_stream_frames(
    frames: impl IntoIterator<Item = ConnectFrame>,
) -> Result<CursorTabStream> {
    let mut accumulator = StreamAccumulator::default();
    for frame in frames {
        if accumulator.push_frame(frame)? {
            break;
        }
    }
    Ok(accumulator.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{edits::repeats_current_line, response::ModelInfo};
    use anyhow::Context as _;
    use language::Bias;

    #[test]
    fn accumulate_stream_frames_stops_at_done_stream_and_strips_leading_eol() -> Result<()> {
        let first = StreamCppResponse {
            text: "\nfirst".into(),
            should_remove_leading_eol: Some(true),
            ..Default::default()
        };
        let done = StreamCppResponse {
            text: " edit".into(),
            done_stream: Some(true),
            cursor_prediction_target: Some(CursorPredictionTarget {
                relative_path: "src/main.rs".into(),
                line_number_one_indexed: 2,
                expected_content: "first edit".into(),
                should_retrigger_cpp: false,
            }),
            ..Default::default()
        };
        let stale = StreamCppResponse {
            text: "stale".into(),
            ..Default::default()
        };

        let stream = accumulate_stream_frames([
            ConnectFrame::Message(Box::new(first)),
            ConnectFrame::Message(Box::new(done)),
            ConnectFrame::Message(Box::new(stale)),
        ])?;

        assert_eq!(stream.edits.len(), 1);
        assert_eq!(stream.edits[0].text, "first edit");
        assert_eq!(
            stream
                .cursor_prediction_target
                .as_ref()
                .map(|target| target.should_retrigger_cpp),
            Some(false)
        );
        Ok(())
    }

    #[test]
    fn accumulate_stream_frames_finalizes_edits_at_done_edit() -> Result<()> {
        let first_range = StreamCppResponse {
            begin_edit: Some(true),
            range_to_replace: Some(RangeToReplace {
                start_line: 10,
                end_line: 11,
                start_column: 0,
                end_column: 0,
            }),
            binding_id: Some("edit-1".into()),
            ..Default::default()
        };
        let first_text = StreamCppResponse {
            text: "first".into(),
            ..Default::default()
        };
        let first_cursor = StreamCppResponse {
            cursor_prediction_target: Some(CursorPredictionTarget {
                relative_path: "src/main.rs".into(),
                line_number_one_indexed: 11,
                expected_content: "first edit".into(),
                should_retrigger_cpp: true,
            }),
            ..Default::default()
        };
        let first_done = StreamCppResponse {
            text: " edit".into(),
            done_edit: Some(true),
            ..Default::default()
        };
        let second_begin = StreamCppResponse {
            begin_edit: Some(true),
            range_to_replace: Some(RangeToReplace {
                start_line: 20,
                end_line: 21,
                start_column: 0,
                end_column: 1,
            }),
            text: "\n}".into(),
            should_remove_leading_eol: Some(true),
            binding_id: Some("edit-2".into()),
            done_edit: Some(true),
            done_stream: Some(true),
            ..Default::default()
        };

        let stream = accumulate_stream_frames([
            ConnectFrame::Message(Box::new(first_range)),
            ConnectFrame::Message(Box::new(first_text)),
            ConnectFrame::Message(Box::new(first_cursor)),
            ConnectFrame::Message(Box::new(first_done)),
            ConnectFrame::Message(Box::new(second_begin)),
        ])?;

        assert_eq!(stream.edits.len(), 2);
        assert_eq!(stream.edits[0].text, "first edit");
        assert_eq!(stream.edits[0].binding_id.as_deref(), Some("edit-1"));
        assert_eq!(
            stream.edits[0].range.map(|range| range.start_line),
            Some(10)
        );
        assert_eq!(
            stream.edits[0]
                .cursor_prediction_target
                .as_ref()
                .map(|target| target.line_number_one_indexed),
            Some(11)
        );
        assert_eq!(stream.edits[1].text, "}");
        assert_eq!(stream.edits[1].binding_id.as_deref(), Some("edit-2"));
        assert_eq!(
            stream.edits[1].range.map(|range| range.start_line),
            Some(20)
        );
        assert_eq!(
            stream
                .cursor_prediction_target
                .as_ref()
                .map(|target| target.line_number_one_indexed),
            Some(11)
        );
        Ok(())
    }

    #[test]
    fn accumulate_stream_frames_keeps_cursor_target_between_edits() -> Result<()> {
        let first = StreamCppResponse {
            range_to_replace: Some(RangeToReplace {
                start_line: 1,
                end_line: 1,
                start_column: 0,
                end_column: 1,
            }),
            text: "one".into(),
            done_edit: Some(true),
            ..Default::default()
        };
        let between = StreamCppResponse {
            cursor_prediction_target: Some(CursorPredictionTarget {
                relative_path: "src/main.rs".into(),
                line_number_one_indexed: 4,
                expected_content: "two".into(),
                should_retrigger_cpp: false,
            }),
            ..Default::default()
        };
        let second = StreamCppResponse {
            begin_edit: Some(true),
            range_to_replace: Some(RangeToReplace {
                start_line: 3,
                end_line: 3,
                start_column: 0,
                end_column: 1,
            }),
            text: "two".into(),
            done_edit: Some(true),
            done_stream: Some(true),
            ..Default::default()
        };

        let stream = accumulate_stream_frames([
            ConnectFrame::Message(Box::new(first)),
            ConnectFrame::Message(Box::new(between)),
            ConnectFrame::Message(Box::new(second)),
        ])?;

        assert_eq!(stream.edits.len(), 2);
        assert!(stream.edits[0].cursor_prediction_target.is_none());
        assert!(stream.edits[1].cursor_prediction_target.is_none());
        assert_eq!(
            stream
                .cursor_prediction_target
                .as_ref()
                .map(|target| (target.line_number_one_indexed, target.should_retrigger_cpp)),
            Some((4, false))
        );
        Ok(())
    }

    #[test]
    fn should_remove_leading_eol_applies_to_the_following_edit() -> Result<()> {
        let flag = StreamCppResponse {
            should_remove_leading_eol: Some(true),
            ..Default::default()
        };
        let begin = StreamCppResponse {
            begin_edit: Some(true),
            range_to_replace: Some(RangeToReplace {
                start_line: 8,
                end_line: 8,
                start_column: 0,
                end_column: 1,
            }),
            text: "\n}".into(),
            done_edit: Some(true),
            done_stream: Some(true),
            ..Default::default()
        };

        let stream = accumulate_stream_frames([
            ConnectFrame::Message(Box::new(flag)),
            ConnectFrame::Message(Box::new(begin)),
        ])?;

        assert_eq!(stream.edits.len(), 1);
        assert_eq!(stream.edits[0].text, "}");
        Ok(())
    }

    #[test]
    fn non_multidiff_keeps_text_with_range_after_done_edit() -> Result<()> {
        let stream = accumulate_stream_frames(
            [
                StreamCppResponse {
                    model_info: Some(ModelInfo {
                        is_fused_cursor_prediction_model: true,
                        is_multidiff_model: false,
                    }),
                    text: "  {\n    name: \"復古\",\n  },".into(),
                    ..Default::default()
                },
                StreamCppResponse {
                    done_edit: Some(true),
                    ..Default::default()
                },
                StreamCppResponse {
                    range_to_replace: Some(RangeToReplace {
                        start_line: 2,
                        end_line: 2,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                StreamCppResponse {
                    done_stream: Some(true),
                    ..Default::default()
                },
            ]
            .map(|message| ConnectFrame::Message(Box::new(message))),
        )?;

        assert_eq!(stream.edits.len(), 1);
        let edit = stream.edits.first().context("missing replacement")?;
        let (range, replacement) = edit.replacement(PointUtf16::new(1, 4), "    ")?;
        let mut document = language::Rope::from(
            "const locations = [\n    name: \"復古\",\n  { name: \"next\" },\n];",
        );
        let start = document.clip_point_utf16(range.start, Bias::Left);
        let end = document.clip_point_utf16(range.end, Bias::Right);
        document.replace(
            document.point_utf16_to_offset(start)..document.point_utf16_to_offset(end),
            replacement,
        );
        assert_eq!(
            document.to_string(),
            "const locations = [\n  {\n    name: \"復古\",\n  },\n  { name: \"next\" },\n];"
        );
        Ok(())
    }

    #[test]
    fn legacy_completion_replaces_from_suggestion_start_line_to_cursor() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "console.log(\"hello world\")".into(),
            range: None,
            suggestion_start_line: Some(3),
            cursor_prediction_target: None,
            ..Default::default()
        };

        let (range, text) = completion.replacement(PointUtf16::new(3, 11), "different prefix")?;

        assert_eq!(range.start.0, PointUtf16::new(3, 0));
        assert_eq!(range.end.0, PointUtf16::new(3, 11));
        assert_eq!(text, "console.log(\"hello world\")");
        Ok(())
    }

    #[test]
    fn explicit_completion_range_takes_precedence() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "replacement".into(),
            range: Some(RangeToReplace {
                start_line: 1,
                start_column: 2,
                end_line: 4,
                end_column: 5,
            }),
            suggestion_start_line: Some(3),
            cursor_prediction_target: None,
            ..Default::default()
        };

        let (range, text) = completion.replacement(PointUtf16::new(3, 11), "ignored")?;

        assert_eq!(range.start.0, PointUtf16::new(0, 0));
        assert_eq!(range.end.0, PointUtf16::new(3, u32::MAX));
        assert_eq!(text, "replacement");
        Ok(())
    }

    #[test]
    fn cursor_line_range_maps_one_based_inclusive_lines() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "replacement loop".into(),
            range: Some(RangeToReplace {
                start_line: 11,
                end_line: 14,
                start_column: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        let (range, text) = completion.replacement(PointUtf16::new(13, 1), "}")?;

        assert_eq!(range.start.0, PointUtf16::new(10, 0));
        assert_eq!(range.end.0, PointUtf16::new(13, u32::MAX));
        assert_eq!(text, "replacement loop");
        Ok(())
    }

    #[test]
    fn explicit_line_range_takes_precedence_over_whitespace_prefix() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "    D: Infinity,\n    finish: Infinity\n}".into(),
            range: Some(RangeToReplace {
                start_line: 16,
                end_line: 17,
                start_column: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        let (range, text) = completion.replacement(PointUtf16::new(16, 2), "  ")?;

        assert_eq!(range.start.0, PointUtf16::new(15, 0));
        assert_eq!(range.end.0, PointUtf16::new(16, u32::MAX));
        assert_eq!(text, "    D: Infinity,\n    finish: Infinity\n}");
        Ok(())
    }

    #[test]
    fn full_line_completion_without_range_inserts_only_unmatched_suffix() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "console.log(\"hello world\");".into(),
            range: None,
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        let cursor = PointUtf16::new(3, 10);
        let (range, text) = completion.replacement(cursor, "console.lo")?;

        assert_eq!(range.start.0, cursor);
        assert_eq!(range.end.0, cursor);
        assert_eq!(text, "g(\"hello world\");");
        Ok(())
    }

    #[test]
    fn suffix_completion_without_range_is_inserted_at_cursor() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "g(\"hello world\");".into(),
            range: None,
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        let cursor = PointUtf16::new(3, 10);
        let (range, text) = completion.replacement(cursor, "console.lo")?;

        assert_eq!(range.start.0, cursor);
        assert_eq!(range.end.0, cursor);
        assert_eq!(text, "g(\"hello world\");");
        Ok(())
    }

    #[test]
    fn typed_prefix_takes_precedence_over_reversed_explicit_range() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "console.log(\"Hello World\");".into(),
            range: Some(RangeToReplace {
                start_line: 0,
                start_column: 8,
                end_line: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };
        let cursor = PointUtf16::new(0, 8);

        let (range, text) = completion.replacement(cursor, "console.")?;

        assert_eq!(range.start.0, cursor);
        assert_eq!(range.end.0, cursor);
        assert_eq!(text, "log(\"Hello World\");");
        Ok(())
    }

    #[test]
    fn reversed_explicit_range_for_multiline_continuation_inserts_at_cursor() -> Result<()> {
        let completion = CursorTabCompletion {
            text: "\nget_data(\"https://example.com/posts\");".into(),
            range: Some(RangeToReplace {
                start_line: 6,
                start_column: 7,
                end_line: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };
        let cursor = PointUtf16::new(6, 55);

        let (range, text) =
            completion.replacement(cursor, "get_data(\"https://example.com/posts\");")?;

        assert_eq!(range.start.0, cursor);
        assert_eq!(range.end.0, cursor);
        assert_eq!(text, "\nget_data(\"https://example.com/posts\");");
        Ok(())
    }

    #[test]
    fn suppresses_reversed_range_completion_that_echoes_document_at_end() {
        let contents = "function getRandomNumber(min, max) {\n    return max;\n}\n\nconsole.log(getRandomNumber(1, 10));";
        let mut completion = CursorTabCompletion {
            text: contents.into(),
            range: Some(RangeToReplace {
                start_line: 1,
                start_column: 5,
                end_line: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        completion.normalize_document_echo(contents, true);

        assert!(completion.text.is_empty());
    }

    #[test]
    fn suppresses_reversed_range_completion_that_echoes_document_twice_at_end() {
        let contents = "function getRandomNumber(min, max) {\n    return max;\n}\n\nconsole.log(getRandomNumber(1, 10));";
        let mut completion = CursorTabCompletion {
            text: format!("{contents}\n\n{contents}"),
            range: Some(RangeToReplace {
                start_line: 1,
                start_column: 5,
                end_line: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        completion.normalize_document_echo(contents, true);

        assert!(completion.text.is_empty());
    }

    #[test]
    fn strips_echoed_document_suffix_without_replacing_existing_text() {
        let current_line = "get_data(\"https://example.com/posts\");";
        let contents =
            format!("async function get_data() {{\n    return response;\n}}\n\n{current_line}");
        let mut completion = CursorTabCompletion {
            text: format!("}}\n\n{current_line}\n{current_line}\n{current_line}"),
            range: Some(RangeToReplace {
                start_line: 5,
                start_column: 8,
                end_line: 0,
                end_column: 0,
            }),
            suggestion_start_line: None,
            cursor_prediction_target: None,
            ..Default::default()
        };

        completion.normalize_document_echo(&contents, true);

        assert_eq!(completion.text, format!("\n{current_line}\n{current_line}"));
        assert!(repeats_current_line(&completion.text, current_line));
    }
}
