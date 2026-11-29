use anyhow::{Context as _, Result};
use edit_prediction::{EditPredictionStore, StoredEvent, example_spec::RecentFile};
use edit_prediction_types::EditPredictionRequestTrigger;
use gpui::{App, Entity};
use language::{
    Anchor, Buffer, BufferSnapshot, DiagnosticEntry, Point, PointUtf16, RelatedLocation,
    ToPointUtf16,
};
use lsp::DiagnosticSeverity;
use project::Project;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    path::Path,
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use time::UtcOffset;
use zeta_prompt::RelatedFile;

use crate::request::{
    AdditionalFile, CodeBlock, CodeRange, CodeResult, CursorPosition, FileDiffHistory, LineRange,
    LinterError, Position, RelatedInformation, StreamCppRequest, StreamCppRequestInput,
};

const UNTITLED_FILE_PATH: &str = "Untitled-1";
const RECENTLY_OPENED_FILE_CONTEXT_ROWS: u32 = 100;

pub(crate) struct CursorTabRequestContext {
    pub file_diff_histories: Vec<FileDiffHistory>,
    pub additional_files: Vec<AdditionalFile>,
    pub code_results: Vec<CodeResult>,
}

impl CursorTabRequestContext {
    pub(crate) fn gather(
        project: &Entity<Project>,
        edit_prediction_store: &Entity<EditPredictionStore>,
        active_buffer: &Entity<Buffer>,
        cursor_position: Anchor,
        cx: &mut App,
    ) -> Self {
        let (events, related_files, recently_opened_files) =
            edit_prediction_store.update(cx, |store, cx| {
                store.register_buffer(active_buffer, project, cx);
                store.refresh_context(project, active_buffer, cursor_position, cx);
                (
                    store.edit_history_for_project(project, cx),
                    store.context_for_project_with_buffers(project, cx),
                    store.recently_opened_files_for_project(project),
                )
            });

        let buffer = active_buffer.read(cx);
        let current_file_relative_path = relative_workspace_path(buffer);
        let current_file_full_path = buffer
            .file()
            .map(|file| file.full_path(cx).to_string_lossy().into_owned());

        let mut context = Self {
            file_diff_histories: file_diff_histories(
                events,
                current_file_full_path.as_deref(),
                &current_file_relative_path,
            ),
            additional_files: Vec::new(),
            code_results: Vec::new(),
        };
        context.add_related_files(related_files, active_buffer, cx);
        context.add_recently_opened_files(project, recently_opened_files, active_buffer, cx);
        context
    }

    fn add_related_files(
        &mut self,
        related_files: Vec<(RelatedFile, Entity<Buffer>)>,
        active_buffer: &Entity<Buffer>,
        cx: &App,
    ) {
        for (related_file, buffer) in related_files {
            if buffer == *active_buffer {
                continue;
            }
            let path = related_file.path.to_string_lossy().into_owned();
            let snapshot = buffer.read(cx).snapshot();
            let mut visible_range_content = Vec::new();
            let mut start_line_number_one_indexed = Vec::new();
            let mut visible_ranges = Vec::new();

            for excerpt in related_file.excerpts {
                let start_row = excerpt.row_range.start.min(snapshot.max_point().row);
                let end_row = excerpt.row_range.end.min(snapshot.max_point().row);
                visible_range_content.push(excerpt.text.to_string());
                start_line_number_one_indexed.push(saturating_i32(start_row.saturating_add(1)));
                visible_ranges.push(line_range(start_row, end_row));
                self.code_results.push(CodeResult {
                    code_block: Some(CodeBlock {
                        relative_workspace_path: path.clone(),
                        file_contents: None,
                        range: Some(CodeRange {
                            start_position: Some(Position {
                                line: saturating_i32(start_row),
                                column: 0,
                            }),
                            end_position: Some(Position {
                                line: saturating_i32(end_row),
                                column: saturating_i32(snapshot.line_len(end_row)),
                            }),
                        }),
                        contents: excerpt.text.to_string(),
                    }),
                    score: 1.0 / (excerpt.order.saturating_add(1) as f32),
                });
            }

            if !visible_range_content.is_empty() {
                self.additional_files.push(AdditionalFile {
                    relative_workspace_path: path,
                    is_open: true,
                    visible_range_content,
                    last_viewed_at: None,
                    start_line_number_one_indexed,
                    visible_ranges,
                });
            }
        }
    }

    fn add_recently_opened_files(
        &mut self,
        project: &Entity<Project>,
        recently_opened_files: Vec<RecentFile>,
        active_buffer: &Entity<Buffer>,
        cx: &App,
    ) {
        let recently_opened_by_path: HashMap<Arc<Path>, Option<usize>> = recently_opened_files
            .into_iter()
            .map(|file| (file.path, file.cursor_position))
            .collect();
        let related_file_paths: HashSet<String> = self
            .additional_files
            .iter()
            .map(|file| file.relative_workspace_path.clone())
            .collect();
        for buffer in project.read(cx).opened_buffers(cx) {
            if buffer == *active_buffer {
                continue;
            }
            let snapshot = buffer.read(cx).snapshot();
            let Some(file) = snapshot.file() else {
                continue;
            };
            let path = file.path().as_std_path();
            let path_string = path.to_string_lossy().into_owned();
            if related_file_paths.contains(&path_string) {
                continue;
            }
            let Some(cursor_offset) = recently_opened_by_path.get(path).copied().flatten() else {
                continue;
            };
            let cursor_row = snapshot
                .offset_to_point(cursor_offset.min(snapshot.len()))
                .row;
            let start_row = cursor_row.saturating_sub(RECENTLY_OPENED_FILE_CONTEXT_ROWS);
            let end_row = cursor_row
                .saturating_add(RECENTLY_OPENED_FILE_CONTEXT_ROWS)
                .min(snapshot.max_point().row);
            let content = snapshot
                .text_for_range(
                    Point::new(start_row, 0)..Point::new(end_row, snapshot.line_len(end_row)),
                )
                .collect();
            self.additional_files.push(AdditionalFile {
                relative_workspace_path: path_string,
                is_open: true,
                visible_range_content: vec![content],
                last_viewed_at: None,
                start_line_number_one_indexed: vec![saturating_i32(start_row.saturating_add(1))],
                visible_ranges: vec![line_range(start_row, end_row)],
            });
        }
    }
}

fn file_diff_histories(
    events: Vec<StoredEvent>,
    current_file_full_path: Option<&str>,
    current_file_relative_path: &str,
) -> Vec<FileDiffHistory> {
    let mut diffs_by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for event in events {
        let zeta_prompt::Event::BufferChange { path, diff, .. } = event.event.as_ref();
        let file_name = cursor_relative_history_path(
            &path.to_string_lossy(),
            current_file_full_path,
            current_file_relative_path,
        );
        diffs_by_file
            .entry(file_name)
            .or_default()
            .push(diff.clone());
    }
    diffs_by_file
        .into_iter()
        .map(|(file_name, diff_history)| FileDiffHistory {
            file_name,
            diff_history,
            diff_history_timestamps: Vec::new(),
        })
        .collect()
}

fn cursor_relative_history_path(
    history_path: &str,
    current_file_full_path: Option<&str>,
    current_file_relative_path: &str,
) -> String {
    if history_path == current_file_relative_path {
        return history_path.to_owned();
    }
    if current_file_full_path == Some(history_path) {
        return current_file_relative_path.to_owned();
    }
    if let Some(full_path) = current_file_full_path
        && let Some(prefix) = full_path.strip_suffix(current_file_relative_path)
        && !prefix.is_empty()
        && let Some(relative) = history_path.strip_prefix(prefix)
        && !relative.is_empty()
    {
        return relative.to_owned();
    }
    history_path.to_owned()
}

fn relative_workspace_path(buffer: &Buffer) -> String {
    buffer
        .file()
        .map(|file| file.path().as_std_path().to_string_lossy().into_owned())
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| UNTITLED_FILE_PATH.to_string())
}

pub(crate) struct CurrentFileMetadata {
    pub relative_workspace_path: String,
    pub workspace_root_path: String,
    pub language_id: String,
}

impl CurrentFileMetadata {
    pub(crate) fn new(buffer: &Buffer, cx: &App) -> Self {
        let workspace_root_path = buffer
            .file()
            .and_then(|file| file.as_local())
            .map(|file| {
                let mut root = file.abs_path(cx);
                for _ in file.path().as_std_path().components() {
                    root.pop();
                }
                root
            })
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let language_id = buffer
            .language()
            .map(|language| language.name().lsp_id())
            .unwrap_or_else(|| "plaintext".to_string());
        Self {
            relative_workspace_path: relative_workspace_path(buffer),
            workspace_root_path,
            language_id,
        }
    }
}

pub(crate) fn intent_source(trigger: EditPredictionRequestTrigger) -> &'static str {
    match trigger {
        EditPredictionRequestTrigger::DiagnosticNavigation => "linter_errors",
        EditPredictionRequestTrigger::Explicit => "manual_trigger",
        EditPredictionRequestTrigger::LSPCompletionAccepted => "lsp_suggestions",
        EditPredictionRequestTrigger::PredictionAccepted
        | EditPredictionRequestTrigger::PredictionPartiallyAccepted => "cursor_prediction",
        EditPredictionRequestTrigger::BufferEdit => "editor_change",
        EditPredictionRequestTrigger::EditorCreated
        | EditPredictionRequestTrigger::ProviderChanged
        | EditPredictionRequestTrigger::UserInfoChanged
        | EditPredictionRequestTrigger::VimModeChanged
        | EditPredictionRequestTrigger::SettingsChanged
        | EditPredictionRequestTrigger::CursorClick
        | EditPredictionRequestTrigger::Other => "typing",
    }
}

pub(crate) struct RequestClock {
    started_at: Instant,
    client_time: f64,
    client_timezone_offset: Option<f64>,
}

impl RequestClock {
    pub(crate) fn new(started_at: Instant) -> Result<Self> {
        let client_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("system clock is before the Unix epoch")?
            .as_millis() as f64;
        let client_timezone_offset = UtcOffset::current_local_offset()
            .ok()
            .map(|offset| -f64::from(offset.whole_minutes()));
        Ok(Self {
            started_at,
            client_time,
            client_timezone_offset,
        })
    }
}

pub(crate) fn build_stream_cpp_request(
    snapshot: &BufferSnapshot,
    cursor: PointUtf16,
    file: CurrentFileMetadata,
    context: CursorTabRequestContext,
    model: String,
    intent_source: &str,
    clock: RequestClock,
) -> Result<StreamCppRequest> {
    let contents = snapshot.text();
    StreamCppRequestInput {
        relative_workspace_path: file.relative_workspace_path,
        workspace_root_path: file.workspace_root_path,
        sha_256_hash: Some(sha_256(&contents)),
        file_version: file_version(snapshot),
        contents,
        cursor_position: CursorPosition {
            line: i32::try_from(cursor.row)?,
            column: i32::try_from(cursor.column)?,
        },
        selection: None,
        language_id: file.language_id,
        linter_errors: linter_errors(snapshot),
        file_diff_histories: context.file_diff_histories,
        merged_diff_histories: Vec::new(),
        additional_files: context.additional_files,
        code_results: context.code_results,
        model_name: Some(model),
        intent_source: Some(intent_source.to_string()),
        workspace_id: None,
        client_time: clock.client_time,
        time_since_request_start: clock.started_at.elapsed().as_millis() as f64,
        time_at_request_send: clock.client_time,
        client_timezone_offset: clock.client_timezone_offset,
        supports_cpt: true,
        supports_crlf_cpt: true,
    }
    .build()
}

pub(crate) fn sha_256(contents: &str) -> String {
    format!("{:x}", Sha256::digest(contents.as_bytes()))
}

pub(crate) fn file_version(snapshot: &BufferSnapshot) -> Option<i32> {
    snapshot
        .version()
        .most_recent()
        .and_then(|timestamp| i32::try_from(timestamp.value).ok())
}

fn linter_errors(snapshot: &BufferSnapshot) -> Vec<LinterError> {
    snapshot
        .diagnostic_entries_in_range(0..snapshot.len(), false)
        .map(|entry| linter_error(snapshot, entry))
        .collect()
}

fn linter_error(snapshot: &BufferSnapshot, entry: &DiagnosticEntry<Anchor>) -> LinterError {
    let range =
        entry.range.start.to_point_utf16(snapshot)..entry.range.end.to_point_utf16(snapshot);
    LinterError {
        message: entry.diagnostic.message.as_str().to_owned(),
        range: Some(code_range(range)),
        source: entry.diagnostic.source.clone(),
        related_information: entry
            .related_information
            .as_deref()
            .into_iter()
            .flatten()
            .map(|information| RelatedInformation {
                message: information.message.clone(),
                range: Some(match &information.location {
                    RelatedLocation::InBuffer(range) => code_range(
                        range.start.to_point_utf16(snapshot)..range.end.to_point_utf16(snapshot),
                    ),
                    RelatedLocation::InAnotherFile(location) => CodeRange {
                        start_position: Some(position_from_lsp(location.range.start)),
                        end_position: Some(position_from_lsp(location.range.end)),
                    },
                }),
            })
            .collect(),
        severity: Some(match entry.diagnostic.severity {
            DiagnosticSeverity::ERROR => 1,
            DiagnosticSeverity::WARNING => 2,
            DiagnosticSeverity::INFORMATION => 3,
            DiagnosticSeverity::HINT => 4,
            _ => 0,
        }),
        is_stale: Some(entry.diagnostic.is_disk_based),
    }
}

fn code_range(range: Range<PointUtf16>) -> CodeRange {
    CodeRange {
        start_position: Some(position(range.start)),
        end_position: Some(position(range.end)),
    }
}

fn position(point: PointUtf16) -> Position {
    Position {
        line: saturating_i32(point.row),
        column: saturating_i32(point.column),
    }
}

fn position_from_lsp(position: lsp::Position) -> Position {
    Position {
        line: saturating_i32(position.line),
        column: saturating_i32(position.character),
    }
}

fn line_range(start_row: u32, end_row: u32) -> LineRange {
    LineRange {
        start_line_number: saturating_i32(start_row),
        end_line_number_inclusive: saturating_i32(end_row),
    }
}

fn saturating_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;
    use language::{Diagnostic, DiagnosticSet, LanguageServerId};

    #[gpui::test]
    fn sends_every_diagnostic_with_related_information(cx: &mut gpui::TestAppContext) {
        let text = "fn main() {\n    unknown();\n}\n";
        let buffer = cx.new(|cx| Buffer::local(text, cx));
        buffer.update(cx, |buffer, cx| {
            let snapshot = buffer.snapshot();
            let mut error = DiagnosticEntry::new(
                PointUtf16::new(1, 4)..PointUtf16::new(1, 11),
                Diagnostic {
                    message: "cannot find function `unknown`".into(),
                    severity: DiagnosticSeverity::ERROR,
                    source: Some("rust-analyzer".into()),
                    is_disk_based: true,
                    is_primary: true,
                    ..Default::default()
                },
            );
            error.related_information = Some(Arc::from([
                language::RelatedInformation {
                    message: "not found in this scope".into(),
                    location: RelatedLocation::InBuffer(
                        PointUtf16::new(0, 3)..PointUtf16::new(0, 7),
                    ),
                },
                language::RelatedInformation {
                    message: "defined here".into(),
                    location: RelatedLocation::InAnotherFile(lsp::Location {
                        uri: lsp::Uri::from_file_path("/work/other.rs").expect("uri"),
                        range: lsp::Range::new(lsp::Position::new(4, 1), lsp::Position::new(4, 8)),
                    }),
                },
            ]));
            let warning = DiagnosticEntry::new(
                PointUtf16::new(0, 3)..PointUtf16::new(0, 7),
                Diagnostic {
                    message: "unused function".into(),
                    severity: DiagnosticSeverity::WARNING,
                    source: Some("rustc".into()),
                    ..Default::default()
                },
            );
            let hint = DiagnosticEntry::new(
                PointUtf16::new(2, 0)..PointUtf16::new(2, 1),
                Diagnostic {
                    message: "consider adding a return type".into(),
                    severity: DiagnosticSeverity::HINT,
                    ..Default::default()
                },
            );
            buffer.update_diagnostics(
                LanguageServerId(1),
                DiagnosticSet::new([error, warning, hint], &snapshot),
                cx,
            );
        });

        let errors = cx.update(|cx| linter_errors(&buffer.read(cx).snapshot()));
        assert_eq!(errors.len(), 3);
        assert_eq!(errors[0].message, "unused function");
        assert_eq!(errors[0].severity, Some(2));
        assert!(errors[0].related_information.is_empty());
        assert_eq!(errors[1].message, "cannot find function `unknown`");
        assert_eq!(errors[1].severity, Some(1));
        assert_eq!(errors[1].is_stale, Some(true));
        assert_eq!(
            errors[1]
                .range
                .and_then(|range| range.start_position)
                .map(|position| (position.line, position.column)),
            Some((1, 4))
        );
        assert_eq!(errors[1].related_information.len(), 2);
        assert_eq!(
            errors[1].related_information[0].message,
            "not found in this scope"
        );
        assert_eq!(
            errors[1].related_information[0]
                .range
                .and_then(|range| range.end_position)
                .map(|position| (position.line, position.column)),
            Some((0, 7))
        );
        assert_eq!(errors[1].related_information[1].message, "defined here");
        assert_eq!(
            errors[1].related_information[1]
                .range
                .and_then(|range| range.start_position)
                .map(|position| (position.line, position.column)),
            Some((4, 1))
        );
        assert_eq!(errors[2].message, "consider adding a return type");
        assert_eq!(errors[2].severity, Some(4));
    }

    #[test]
    fn current_file_history_path_matches_current_file() {
        assert_eq!(
            cursor_relative_history_path(
                "cantopop-map/src/app/common/locations.ts",
                Some("cantopop-map/src/app/common/locations.ts"),
                "src/app/common/locations.ts",
            ),
            "src/app/common/locations.ts"
        );
        assert_eq!(
            cursor_relative_history_path(
                "src/app/common/locations.ts",
                Some("cantopop-map/src/app/common/locations.ts"),
                "src/app/common/locations.ts",
            ),
            "src/app/common/locations.ts"
        );
        assert_eq!(
            cursor_relative_history_path(
                "cantopop-map/src/other.ts",
                Some("cantopop-map/src/app/common/locations.ts"),
                "src/app/common/locations.ts",
            ),
            "src/other.ts"
        );
        assert_eq!(
            cursor_relative_history_path("external/lib.rs", None, "src/main.rs"),
            "external/lib.rs"
        );
    }
}
