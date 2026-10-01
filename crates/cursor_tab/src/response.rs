use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct StreamCppResponse {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(int32, optional, tag = "2")]
    pub suggestion_start_line: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    pub suggestion_confidence: Option<i32>,
    #[prost(bool, optional, tag = "4")]
    pub done_stream: Option<bool>,
    #[prost(string, optional, tag = "5")]
    pub debug_model_output: Option<String>,
    #[prost(string, optional, tag = "6")]
    pub debug_model_input: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub debug_stream_time: Option<String>,
    #[prost(string, optional, tag = "8")]
    pub debug_total_time: Option<String>,
    #[prost(string, optional, tag = "9")]
    pub debug_ttft_time: Option<String>,
    #[prost(string, optional, tag = "10")]
    pub debug_server_timing: Option<String>,
    #[prost(message, optional, tag = "11")]
    pub range_to_replace: Option<RangeToReplace>,
    #[prost(message, optional, tag = "12")]
    pub cursor_prediction_target: Option<CursorPredictionTarget>,
    #[prost(bool, optional, tag = "13")]
    pub done_edit: Option<bool>,
    #[prost(message, optional, tag = "14")]
    pub model_info: Option<ModelInfo>,
    #[prost(bool, optional, tag = "15")]
    pub begin_edit: Option<bool>,
    #[prost(bool, optional, tag = "16")]
    pub should_remove_leading_eol: Option<bool>,
    #[prost(string, optional, tag = "17")]
    pub binding_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Message)]
pub struct RangeToReplace {
    #[prost(int32, tag = "1")]
    pub start_line: i32,
    #[prost(int32, tag = "2")]
    pub end_line: i32,
    #[prost(int32, tag = "3")]
    pub start_column: i32,
    #[prost(int32, tag = "4")]
    pub end_column: i32,
}

impl RangeToReplace {
    pub(crate) fn debug_summary(&self) -> (i32, i32, i32, i32) {
        (
            self.start_line,
            self.end_line,
            self.start_column,
            self.end_column,
        )
    }
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct CursorPredictionTarget {
    #[prost(string, tag = "1")]
    pub relative_path: String,
    #[prost(int32, tag = "2")]
    pub line_number_one_indexed: i32,
    #[prost(string, tag = "3")]
    pub expected_content: String,
    #[prost(bool, tag = "4")]
    pub should_retrigger_cpp: bool,
}

impl CursorPredictionTarget {
    pub(crate) fn debug_summary(&self) -> (&str, i32, &str, bool) {
        (
            self.relative_path.as_str(),
            self.line_number_one_indexed,
            self.expected_content.as_str(),
            self.should_retrigger_cpp,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Message)]
pub struct ModelInfo {
    #[prost(bool, tag = "1")]
    pub is_fused_cursor_prediction_model: bool,
    #[prost(bool, tag = "2")]
    pub is_multidiff_model: bool,
}
