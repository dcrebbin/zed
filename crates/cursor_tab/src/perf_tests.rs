//! Latency and payload measurements for the StreamCpp client.
//!
//! The deterministic tests run with `cargo test -p cursor_tab perf -- --nocapture`.
//! The live benchmark talks to the real Cursor API and is ignored by default:
//!
//! ```text
//! CURSOR_TAB_BEARER_TOKEN=... CURSOR_TAB_CLIENT_VERSION=... CURSOR_TAB_SESSION_ID=... \
//!     cargo test -p cursor_tab live_stream_cpp_benchmark -- --ignored --nocapture
//! ```

use anyhow::{Context as _, Result};
use futures::{StreamExt as _, TryStreamExt as _, channel::mpsc};
use gpui::TestAppContext;
use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
use prost::Message as _;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    client::{StreamCppConnection, StreamUpdate},
    connect::{encode_compressed_connect_message, encode_connect_message},
    request::{AdditionalFile, CursorPosition, LineRange, StreamCppRequest, StreamCppRequestInput},
    response::{CursorPredictionTarget, ModelInfo, RangeToReplace, StreamCppResponse},
};

const CONNECT_END_STREAM_FLAG: u8 = 0x02;

fn request_for(contents: &str, additional_files: Vec<AdditionalFile>) -> Result<StreamCppRequest> {
    let cursor_line = contents.lines().count() / 2;
    StreamCppRequestInput {
        relative_workspace_path: "src/main.rs".into(),
        workspace_root_path: "/workspace".into(),
        contents: contents.into(),
        cursor_position: CursorPosition {
            line: i32::try_from(cursor_line)?,
            column: 0,
        },
        selection: None,
        language_id: "rust".into(),
        file_version: Some(1),
        sha_256_hash: None,
        linter_errors: Vec::new(),
        file_diff_histories: Vec::new(),
        merged_diff_histories: Vec::new(),
        additional_files,
        code_results: Vec::new(),
        model_name: Some("fast".into()),
        intent_source: Some("typing".into()),
        workspace_id: None,
        client_time: 0.0,
        time_since_request_start: 0.0,
        time_at_request_send: 0.0,
        client_timezone_offset: None,
        supports_cpt: true,
        supports_crlf_cpt: true,
    }
    .build()
}

/// Mirrors `add_recently_opened_files`: 100 rows either side of each open file's cursor.
fn open_file_context(source: &str, count: usize) -> Vec<AdditionalFile> {
    let window = source.lines().take(200).collect::<Vec<_>>().join("\n");
    (0..count)
        .map(|index| AdditionalFile {
            relative_workspace_path: format!("src/open_file_{index}.rs"),
            is_open: true,
            visible_range_content: vec![window.clone()],
            last_viewed_at: None,
            start_line_number_one_indexed: vec![1],
            visible_ranges: vec![LineRange {
                start_line_number: 0,
                end_line_number_inclusive: 199,
            }],
        })
        .collect()
}

#[test]
fn perf_request_payload_sizes() -> Result<()> {
    let small = include_str!("response.rs");
    let medium = include_str!("request.rs");
    let large = include_str!("../../editor/src/editor.rs");
    let cases = [
        ("response.rs, no context", small, 0),
        ("request.rs, no context", medium, 0),
        ("request.rs, 5 open files", medium, 5),
        ("editor.rs (windowed), no context", large, 0),
        ("editor.rs (windowed), 5 open files", large, 5),
    ];

    println!(
        "\n{:<40} {:>12} {:>12} {:>7} {:>10}",
        "request", "raw bytes", "gzip bytes", "ratio", "gzip time"
    );
    for (name, contents, open_files) in cases {
        let request = request_for(contents, open_file_context(medium, open_files))?;
        let raw = encode_connect_message(&request)?;
        let started_at = Instant::now();
        let encoded = encode_compressed_connect_message(&request)?;
        let compress_time = started_at.elapsed();
        assert!(encoded.is_compressed);
        assert_eq!(encoded.uncompressed_length + 5, raw.len());
        let ratio = encoded.frame.len() as f64 / raw.len() as f64;
        println!(
            "{name:<40} {:>12} {:>12} {:>6.0}% {:>8.2}ms",
            raw.len(),
            encoded.frame.len(),
            ratio * 100.0,
            compress_time.as_secs_f64() * 1000.0,
        );
        assert!(
            ratio < 0.5,
            "{name}: source code should compress well, got {ratio:.2}"
        );
    }
    Ok(())
}

#[test]
fn compressed_request_round_trips() -> Result<()> {
    let request = request_for(include_str!("request.rs"), Vec::new())?;
    let encoded = encode_compressed_connect_message(&request)?;
    let payload = encoded.frame.get(5..).context("missing payload")?;
    let mut decompressed = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(payload),
        &mut decompressed,
    )?;
    assert_eq!(StreamCppRequest::decode(decompressed.as_slice())?, request);

    let tiny = encode_compressed_connect_message(&ModelInfo::default())?;
    assert!(!tiny.is_compressed);
    Ok(())
}

fn frame(flags: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![flags];
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// A fused multidiff response shaped like the captured fixtures: an edit near
/// the cursor, a second edit further down, then the cursor prediction target.
fn simulated_stream() -> Vec<StreamCppResponse> {
    let mut messages = vec![
        StreamCppResponse {
            model_info: Some(ModelInfo {
                is_fused_cursor_prediction_model: true,
                is_multidiff_model: true,
            }),
            ..Default::default()
        },
        StreamCppResponse {
            range_to_replace: Some(RangeToReplace {
                start_line: 3,
                end_line: 3,
                ..Default::default()
            }),
            should_remove_leading_eol: Some(true),
            ..Default::default()
        },
    ];
    let token = |text: &str| StreamCppResponse {
        text: text.into(),
        ..Default::default()
    };
    messages.extend(["\n    let", " total", " =", " a", " +", " b;"].map(token));
    messages.push(StreamCppResponse {
        done_edit: Some(true),
        ..Default::default()
    });
    messages.push(StreamCppResponse {
        begin_edit: Some(true),
        range_to_replace: Some(RangeToReplace {
            start_line: 8,
            end_line: 8,
            ..Default::default()
        }),
        should_remove_leading_eol: Some(true),
        ..Default::default()
    });
    messages.extend(
        [
            "\n    println!(\"",
            "total",
            " is",
            " {}\",",
            " total",
            ");",
            "\n    total",
            "\n",
        ]
        .map(token),
    );
    messages.push(StreamCppResponse {
        done_edit: Some(true),
        ..Default::default()
    });
    messages.push(StreamCppResponse {
        cursor_prediction_target: Some(CursorPredictionTarget {
            relative_path: "src/main.rs".into(),
            line_number_one_indexed: 12,
            expected_content: "fn main() {".into(),
            should_retrigger_cpp: true,
        }),
        ..Default::default()
    });
    messages.push(StreamCppResponse {
        done_stream: Some(true),
        ..Default::default()
    });
    messages
}

#[gpui::test]
async fn perf_first_edit_is_available_before_stream_completes(cx: &mut TestAppContext) {
    // Warm-connection round trip measured from Australia to us-only.gcpp.cursor.sh.
    // The model timings are assumptions; the live benchmark measures real ones.
    const ROUND_TRIP: Duration = Duration::from_millis(186);
    const MODEL_TIME_TO_FIRST_TOKEN: Duration = Duration::from_millis(150);
    const TIME_PER_FRAME: Duration = Duration::from_millis(20);

    let (body_sender, body_receiver) = mpsc::unbounded::<Vec<u8>>();
    let body_receiver = Arc::new(parking_lot::Mutex::new(Some(body_receiver)));
    let http_client = FakeHttpClient::create(move |_request| {
        let body_receiver = body_receiver.lock().take();
        async move {
            let body_receiver = body_receiver.context("only one request is expected")?;
            let reader = body_receiver.map(Ok::<_, std::io::Error>).into_async_read();
            Ok(Response::builder()
                .status(200)
                .body(AsyncBody::from_reader(reader))?)
        }
    });

    let executor = cx.executor();
    executor
        .spawn({
            let executor = executor.clone();
            async move {
                executor.timer(ROUND_TRIP / 2).await;
                executor.timer(MODEL_TIME_TO_FIRST_TOKEN).await;
                for message in simulated_stream() {
                    executor.timer(TIME_PER_FRAME).await;
                    body_sender
                        .unbounded_send(frame(0, &message.encode_to_vec()))
                        .ok();
                }
                body_sender
                    .unbounded_send(frame(CONNECT_END_STREAM_FLAG, b"{}"))
                    .ok();
            }
        })
        .detach();

    let started_at = executor.now();
    let task = executor.spawn({
        let executor = executor.clone();
        async move {
            let connection = StreamCppConnection {
                http_client: http_client as Arc<dyn HttpClient>,
                api_url: "http://test.example".into(),
                bearer_token: "token".into(),
                client_version: "test".into(),
                request_id: "request".into(),
                session_id: "session".into(),
            };
            let request = request_for("fn main() {\n}\n", Vec::new())?;
            let mut reader = connection
                .stream_cpp(encode_compressed_connect_message(&request)?)
                .await?;
            let mut first_partial = None;
            let mut complete = None;
            while let Some(update) = reader.next_update().await? {
                let elapsed = executor.now() - started_at;
                match update {
                    StreamUpdate::Partial(stream) => {
                        first_partial.get_or_insert((elapsed, stream.edits.len()));
                    }
                    StreamUpdate::Complete(stream) => {
                        complete = Some((elapsed, stream.edits.len()));
                    }
                }
            }
            anyhow::Ok((first_partial, complete))
        }
    });

    for _ in 0..200 {
        executor.advance_clock(Duration::from_millis(5));
        executor.run_until_parked();
    }
    let (first_partial, complete) = task.await.expect("stream should succeed");
    let (first_partial, first_partial_edits) = first_partial.expect("a partial update");
    let (complete, complete_edits) = complete.expect("a complete update");
    println!(
        "\nsimulated stream: first edit usable at {}ms ({first_partial_edits} edit), \
         stream complete at {}ms ({complete_edits} edits); waiting for done_stream costs {}ms",
        first_partial.as_millis(),
        complete.as_millis(),
        (complete - first_partial).as_millis(),
    );
    assert_eq!(first_partial_edits, 1);
    assert_eq!(complete_edits, 2);
    assert!(complete - first_partial >= TIME_PER_FRAME * 12);
}

#[test]
#[ignore = "talks to the live Cursor API; needs CURSOR_TAB_BEARER_TOKEN"]
fn live_stream_cpp_benchmark() -> Result<()> {
    let bearer_token: Arc<str> = std::env::var("CURSOR_TAB_BEARER_TOKEN")
        .context("set CURSOR_TAB_BEARER_TOKEN")?
        .into();
    let client_version =
        std::env::var("CURSOR_TAB_CLIENT_VERSION").context("set CURSOR_TAB_CLIENT_VERSION")?;
    let session_id = std::env::var("CURSOR_TAB_SESSION_ID").context("set CURSOR_TAB_SESSION_ID")?;
    let iterations = std::env::var("CURSOR_TAB_BENCH_ITERATIONS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);

    let contents = include_str!("request.rs");
    let request = request_for(contents, open_file_context(contents, 5))?;
    let compressed = encode_compressed_connect_message(&request)?;
    let uncompressed = crate::connect::EncodedConnectMessage {
        frame: encode_connect_message(&request)?,
        is_compressed: false,
        uncompressed_length: compressed.uncompressed_length,
    };

    let measure = |http_client: Arc<dyn HttpClient>,
                   label: &str,
                   encoded: &crate::connect::EncodedConnectMessage|
     -> Result<()> {
        let connection = StreamCppConnection {
            http_client,
            api_url: crate::CURSOR_TAB_API_URL.into(),
            bearer_token: bearer_token.clone(),
            client_version: client_version.clone(),
            request_id: uuid::Uuid::new_v4().to_string(),
            session_id: session_id.clone(),
        };
        let encoded = crate::connect::EncodedConnectMessage {
            frame: encoded.frame.clone(),
            is_compressed: encoded.is_compressed,
            uncompressed_length: encoded.uncompressed_length,
        };
        let started_at = Instant::now();
        futures::executor::block_on(async {
            let mut reader = connection.stream_cpp(encoded).await?;
            let headers = started_at.elapsed();
            let mut first_edit = None;
            let mut edits = 0;
            while let Some(update) = reader.next_update().await? {
                match update {
                    StreamUpdate::Partial(stream) => {
                        first_edit.get_or_insert(started_at.elapsed());
                        edits = stream.edits.len();
                    }
                    StreamUpdate::Complete(stream) => {
                        edits = stream.edits.len();
                    }
                }
            }
            let first_frame = reader
                .first_frame_at
                .map(|instant| instant.duration_since(started_at).as_millis());
            println!(
                "{label:<28} headers={:>4}ms first_frame={:>4?}ms first_edit={:>4?}ms done={:>4}ms edits={edits}",
                headers.as_millis(),
                first_frame,
                first_edit.map(|duration| duration.as_millis()),
                started_at.elapsed().as_millis(),
            );
            anyhow::Ok(())
        })
    };

    println!(
        "\nrequest: {} bytes raw, {} bytes gzip",
        uncompressed.frame.len(),
        compressed.frame.len()
    );
    let http_client: Arc<dyn HttpClient> =
        Arc::new(reqwest_client::ReqwestClient::user_agent("Zed")?);
    measure(http_client.clone(), "cold connection, gzip", &compressed)?;
    for iteration in 0..iterations {
        measure(
            http_client.clone(),
            &format!("warm #{iteration}, gzip"),
            &compressed,
        )?;
        measure(
            http_client.clone(),
            &format!("warm #{iteration}, uncompressed"),
            &uncompressed,
        )?;
    }
    Ok(())
}
