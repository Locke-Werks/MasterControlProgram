//! `desktop_wait_visual` and downscaled captures through the real server,
//! against a window this process draws. The window never takes focus and lets
//! clicks through.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use windows::core::w;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode,
    ExifOrientationMode,
};
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_REDRAW: u32 = WM_APP + 1;
const WM_STOP: u32 = WM_APP + 2;
const PATCH: i32 = 40;

/// Position of the white patch, or -1 for none, and whether the "clock" is lit.
static PATCH_X: AtomicI32 = AtomicI32::new(-1);
static PATCH_Y: AtomicI32 = AtomicI32::new(-1);
static PATCH_SIZE: AtomicI32 = AtomicI32::new(PATCH);
static CLOCK: AtomicBool = AtomicBool::new(false);
/// The statics describe one window at a time.
static ONE_WINDOW: Mutex<()> = Mutex::new(());

struct Canvas {
    hwnd: isize,
    thread: Option<thread::JoinHandle<()>>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    _only: std::sync::MutexGuard<'static, ()>,
}

unsafe extern "system" fn canvas_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_REDRAW => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
                LRESULT(0)
            }
            WM_STOP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_PAINT => {
                let mut state = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut state);
                let mut area = RECT::default();
                let _ = GetClientRect(hwnd, &mut area);
                // Drawn off screen first, so no poll sees a half-painted window.
                let memory = CreateCompatibleDC(Some(dc));
                let bitmap = CreateCompatibleBitmap(dc, area.right, area.bottom);
                let old = SelectObject(memory, bitmap.into());
                let fill = |rect: RECT, color: u32| {
                    let brush = CreateSolidBrush(COLORREF(color));
                    FillRect(memory, &rect, brush);
                    let _ = DeleteObject(brush.into());
                };
                fill(area, 0x0040_2010);
                SetBkMode(memory, TRANSPARENT);
                SetTextColor(memory, COLORREF(0x0080_8080));
                for y in (60..area.bottom - 20).step_by(24) {
                    let line: Vec<u16> = "Fixture text, drawn to give the image realistic detail. "
                        .repeat(area.right as usize / 300)
                        .encode_utf16()
                        .collect();
                    let _ = TextOutW(memory, 10, y, &line);
                }
                if CLOCK.load(Ordering::Acquire) {
                    fill(clock_rect(area.right), 0x0000_C0C0);
                }
                let (x, y) = (
                    PATCH_X.load(Ordering::Acquire),
                    PATCH_Y.load(Ordering::Acquire),
                );
                let size = PATCH_SIZE.load(Ordering::Acquire);
                if x >= 0 {
                    fill(
                        RECT {
                            left: x,
                            top: y,
                            right: x + size,
                            bottom: y + size,
                        },
                        0x00FF_FFFF,
                    );
                }
                let _ = BitBlt(
                    dc,
                    0,
                    0,
                    area.right,
                    area.bottom,
                    Some(memory),
                    0,
                    0,
                    SRCCOPY,
                );
                SelectObject(memory, old);
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(memory);
                let _ = EndPaint(hwnd, &state);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn clock_rect(width: i32) -> RECT {
    RECT {
        left: width - 60,
        top: 10,
        right: width - 10,
        bottom: 30,
    }
}

impl Canvas {
    fn show(width: i32, height: i32) -> Self {
        let only = ONE_WINDOW.lock().unwrap_or_else(|e| e.into_inner());
        PATCH_X.store(-1, Ordering::Release);
        PATCH_SIZE.store(PATCH, Ordering::Release);
        CLOCK.store(false, Ordering::Release);
        let (ready, response) = mpsc::sync_channel(1);
        let thread = thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            // Away from the edges, where a server in use elsewhere draws its glow.
            let screen_width = GetSystemMetrics(SM_CXSCREEN);
            let screen_height = GetSystemMetrics(SM_CYSCREEN);
            let width = width.min(screen_width * 3 / 4);
            let height = height.min(screen_height * 3 / 4);
            let (x, y) = (screen_width / 8, screen_height / 8);
            let instance = HINSTANCE(GetModuleHandleW(None).expect("test module").0);
            let class = WNDCLASSW {
                lpfnWndProc: Some(canvas_proc),
                hInstance: instance,
                lpszClassName: w!("McpVisualWaitFixture"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                w!("McpVisualWaitFixture"),
                w!("MCP visual wait fixture"),
                WS_POPUP,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )
            .expect("create the canvas");
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).expect("opaque canvas");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(hwnd);
            ready.send((hwnd.0 as isize, x, y, width, height)).unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                DispatchMessageW(&message);
            }
        });
        let (hwnd, x, y, width, height) = response.recv_timeout(RPC_TIMEOUT).expect("canvas");
        thread::sleep(Duration::from_millis(200));
        Self {
            hwnd,
            thread: Some(thread),
            x,
            y,
            width,
            height,
            _only: only,
        }
    }

    fn redraw(&self) {
        unsafe {
            SendMessageW(
                HWND(self.hwnd as *mut _),
                WM_REDRAW,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
        };
    }

    fn patch(&self, x: i32, y: i32) {
        PATCH_X.store(x, Ordering::Release);
        PATCH_Y.store(y, Ordering::Release);
        self.redraw();
    }

    fn clock(&self, lit: bool) {
        CLOCK.store(lit, Ordering::Release);
        self.redraw();
    }

    fn target(&self) -> Value {
        json!({"kind": "region", "x": self.x, "y": self.y, "width": self.width, "height": self.height})
    }

    fn clock_area(&self) -> Value {
        let rect = clock_rect(self.width);
        json!({"x": self.x + rect.left, "y": self.y + rect.top,
               "width": rect.right - rect.left, "height": rect.bottom - rect.top})
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_STOP,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn image_bytes(result: &Value) -> Vec<u8> {
    let image = result["content"]
        .as_array()
        .expect("content")
        .iter()
        .find(|content| content["type"] == "image")
        .unwrap_or_else(|| panic!("no image: {}", text(result)));
    STANDARD
        .decode(image["data"].as_str().expect("image data"))
        .expect("base64 image")
}

/// Decoded size and BGRA pixels.
fn decode(jpeg: &[u8]) -> (u32, u32, Vec<u8>) {
    let stream = InMemoryRandomAccessStream::new().unwrap();
    let writer = DataWriter::CreateDataWriter(&stream).unwrap();
    writer.WriteBytes(jpeg).unwrap();
    writer.StoreAsync().unwrap().join().unwrap();
    writer.FlushAsync().unwrap().join().unwrap();
    writer.DetachStream().unwrap();
    stream.Seek(0).unwrap();
    let decoder = BitmapDecoder::CreateAsync(&stream).unwrap().join().unwrap();
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Ignore,
            &BitmapTransform::new().unwrap(),
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .unwrap()
        .join()
        .unwrap()
        .DetachPixelData()
        .unwrap();
    (
        decoder.PixelWidth().unwrap(),
        decoder.PixelHeight().unwrap(),
        pixels.to_vec(),
    )
}

/// Physical position of the patch center, computed the way a caller would: find
/// it in the image, then apply the reported origin and scale.
fn locate_patch(jpeg: &[u8], capture: &Value) -> (f64, f64) {
    let (width, height, pixels) = decode(jpeg);
    assert_eq!(
        json!([width, height]),
        json!([capture["width"], capture["height"]])
    );
    let (mut sum_x, mut sum_y, mut count) = (0.0, 0.0, 0.0);
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel[..3].iter().all(|channel| *channel > 215) {
            sum_x += (index as u32 % width) as f64 + 0.5;
            sum_y += (index as u32 / width) as f64 + 0.5;
            count += 1.0;
        }
    }
    assert!(count > 0.0, "the patch is not in the image");
    let field = |name: &str| capture[name].as_f64().expect(name);
    (
        field("origin_x") + sum_x / count / field("scale_x"),
        field("origin_y") + sum_y / count / field("scale_y"),
    )
}

fn wait(client: &mut Mcp, arguments: Value) -> (Value, Value) {
    let result = client.tool("desktop_wait_visual", arguments);
    let report = json_text(&result);
    (result, report)
}

#[test]
fn invalid_visual_waits_and_edges_are_refused() {
    let fixture = Fixture::new();
    let mut client = Mcp::launch(&fixture, true);
    for (arguments, expected) in [
        (json!({"until": "change", "timeout_ms": 0}), "timeout_ms"),
        (
            json!({"until": "change", "timeout_ms": 60001}),
            "timeout_ms",
        ),
        (json!({"until": "settled", "quiet_ms": 99}), "quiet_ms"),
        (
            json!({"until": "settled", "quiet_ms": 900, "timeout_ms": 900}),
            "longer than quiet_ms",
        ),
        (
            json!({"until": "change", "min_changed_pixels": 0}),
            "min_changed_pixels",
        ),
        (
            json!({"until": "change", "ignore": [{"x": 0, "y": 0, "width": 0, "height": 1}]}),
            "ignore",
        ),
        (json!({"until": "change", "max_edge": 10}), "max_edge"),
        (
            json!({"until": "change", "baseline_id": "unknown"}),
            "baseline",
        ),
    ] {
        let (_, report) = wait(&mut client, arguments.clone());
        assert_eq!(report["outcome"], "failed", "{arguments}");
        let error = report["error"].as_str().unwrap_or_default();
        assert!(error.contains(expected), "{arguments}: {error}");
    }
    for (tool, arguments) in [
        ("screen_capture", json!({"max_edge": 63})),
        ("desktop_snapshot", json!({"max_edge": 63})),
        (
            "input_batch",
            json!({"steps": [{"do": "pause", "ms": 1}], "max_edge": 63}),
        ),
    ] {
        let result = client.tool(tool, arguments);
        assert_eq!(result["isError"], true, "{tool}");
        assert!(text(&result).contains("max_edge"), "{tool}");
    }
}

#[test]
fn smaller_captures_keep_full_resolution_baselines_and_map_back() {
    let canvas = Canvas::show(700, 420);
    let fixture = Fixture::new();
    let mut client = Mcp::launch(&fixture, true);
    canvas.patch(500, 300);
    let center = (
        f64::from(canvas.x + 500 + PATCH / 2),
        f64::from(canvas.y + 300 + PATCH / 2),
    );
    let near = |found: (f64, f64)| {
        assert!(
            (found.0 - center.0).abs() < 4.0 && (found.1 - center.1).abs() < 4.0,
            "{found:?} is not {center:?}"
        );
    };

    let region =
        json!({"x": canvas.x, "y": canvas.y, "width": canvas.width, "height": canvas.height});
    let full = client.tool("screen_capture", region.clone());
    let full_report = json_text(&full);
    assert_eq!(full_report["width"], canvas.width);
    assert_eq!(full_report["scale_x"], 1.0);
    near(locate_patch(&image_bytes(&full), &full_report));

    let mut small_region = region;
    small_region["max_edge"] = json!("350");
    let small = client.tool("screen_capture", small_region);
    let small_report = json_text(&small);
    assert_eq!(small_report["width"], 350);
    assert!(small_report["limitations"]
        .to_string()
        .contains("physical pixels"));
    near(locate_patch(&image_bytes(&small), &small_report));

    // A one-pixel change survives a shrunken image, because the baseline does
    // not shrink with it.
    let snapshot = |client: &mut Mcp, baseline: &Value| {
        json_text(&client.tool(
            "desktop_snapshot",
            json!({"target": canvas.target(), "accessibility": false, "max_edge": 128,
                   "baseline_id": baseline}),
        ))
    };
    let first = snapshot(&mut client, &Value::Null);
    assert_eq!(first["capture"]["width"], 128);
    PATCH_SIZE.store(PATCH + 1, Ordering::Release);
    canvas.redraw();
    thread::sleep(Duration::from_millis(100));
    let second = snapshot(&mut client, &first["snapshot_id"]);
    assert_eq!(second["changes"]["status"], "compared", "{second}");
    assert_eq!(second["changes"]["changed_pixels"], 2 * PATCH + 1);

    // A pause sends no input, so this only exercises the capture.
    let batch = client.tool(
        "input_batch",
        json!({"steps": [{"do": "pause", "ms": 1}], "capture": canvas.target(), "max_edge": 350}),
    );
    assert_success(&batch);
    let report = text(&batch);
    assert!(report.contains("\"Width\":350"), "{report}");
    assert!(report.contains("Conversion"), "{report}");
}

#[test]
fn visual_waits_report_change_settling_timeout_and_cancellation() {
    let canvas = Canvas::show(700, 420);
    let fixture = Fixture::new();
    let mut client = Mcp::launch(&fixture, true);
    let target = canvas.target();

    // Other captures succeed while the wait runs, and the wait then sees the
    // change.
    let id = client.tool_request(
        "desktop_wait_visual",
        json!({"target": target, "until": "change", "timeout_ms": 15000}),
    );
    thread::sleep(Duration::from_millis(400));
    for _ in 0..12 {
        assert_success(&client.tool(
            "desktop_snapshot",
            json!({"target": target, "accessibility": false, "image": false, "baseline_id": "x"}),
        ));
        thread::sleep(Duration::from_millis(37));
    }
    assert!(!client.pending.contains_key(&id), "the wait ended early");
    canvas.patch(320, 200);
    let result = tool_result(client.response(id, RPC_TIMEOUT));
    let report = json_text(&result);
    assert_eq!(report["outcome"], "satisfied", "{report}");
    assert_eq!(report["image"], "crop");
    assert_eq!(report["changed_pixels"], PATCH * PATCH);
    assert!(report["frames_checked"].as_u64() > Some(2));
    assert_eq!(report["watching_marks"].as_array().map(Vec::len), Some(1));
    let (width, _, _) = decode(&image_bytes(&result));
    assert!(width < 200, "the crop is {width} pixels wide");
    let found = locate_patch(&image_bytes(&result), &report["capture"]);
    assert!(
        (found.0 - f64::from(canvas.x + 340)).abs() < 2.0,
        "{found:?}"
    );
    assert!(
        (found.1 - f64::from(canvas.y + 220)).abs() < 2.0,
        "{found:?}"
    );

    // The returned frame is a baseline: a change between calls is not missed.
    canvas.patch(100, 200);
    thread::sleep(Duration::from_millis(100));
    let (_, report) = wait(
        &mut client,
        json!({"target": target, "until": "change", "baseline_id": report["snapshot_id"],
               "return": "none"}),
    );
    assert_eq!(report["outcome"], "satisfied", "{report}");
    assert_eq!(report["frames_checked"], 1);
    assert_eq!(report["image"], "none");

    // An ignored clock does not wake it, and the timeout still returns a frame.
    let id = client.tool_request(
        "desktop_wait_visual",
        json!({"target": target, "until": "change", "timeout_ms": 1500,
               "ignore": [canvas.clock_area()], "max_edge": 256}),
    );
    for step in 0..4 {
        thread::sleep(Duration::from_millis(250));
        canvas.clock(step % 2 == 0);
    }
    let result = tool_result(client.response(id, RPC_TIMEOUT));
    let report = json_text(&result);
    assert_eq!(report["outcome"], "timed_out", "{report}");
    assert_eq!(report["changed"], false);
    assert_eq!(report["image"], "full");
    assert_eq!(decode(&image_bytes(&result)).0, 256);

    // Settling is measured from the last change, not from the call.
    let id = client.tool_request(
        "desktop_wait_visual",
        json!({"target": target, "until": "settled", "quiet_ms": 700, "timeout_ms": 15000}),
    );
    let started = Instant::now();
    for step in 0..8 {
        thread::sleep(Duration::from_millis(200));
        canvas.patch(100 + step * 10, 100);
    }
    let last_change = started.elapsed();
    let report = json_text(&tool_result(client.response(id, RPC_TIMEOUT)));
    assert_eq!(report["outcome"], "satisfied", "{report}");
    assert_eq!(report["changed"], true);
    assert!(started.elapsed() >= last_change + Duration::from_millis(500));

    let id = client.tool_request(
        "desktop_wait_visual",
        json!({"target": target, "until": "change", "timeout_ms": 15000, "operation_id": "stop-me"}),
    );
    thread::sleep(Duration::from_millis(500));
    let canceled = Instant::now();
    assert_success(&client.tool("desktop_cancel", json!({"operation_id": "stop-me"})));
    let report = json_text(&tool_result(client.response(id, RPC_TIMEOUT)));
    assert_eq!(report["outcome"], "canceled", "{report}");
    assert!(canceled.elapsed() < Duration::from_secs(2));
}

fn tokens(width: u32, height: u32) -> u32 {
    (width.div_ceil(28) * height.div_ceil(28)).min(4784)
}

/// Prints the numbers for the design document's targets. The idle part lasts
/// `MCP_MEASURE_IDLE_SECONDS`, 60 unless set.
#[test]
#[ignore = "a measurement, not a check; shows a large fixture window for over a minute"]
fn measure_visual_wait() {
    let canvas = Canvas::show(1400, 900);
    let fixture = Fixture::new();
    let mut client = Mcp::launch(&fixture, true);
    let target = canvas.target();

    let mut delays = Vec::new();
    let mut crop = (0, 0, 0);
    for trial in 0..40 {
        canvas.patch(-1, 0);
        thread::sleep(Duration::from_millis(60));
        let id = client.tool_request(
            "desktop_wait_visual",
            json!({"target": target, "until": "change", "timeout_ms": 10000}),
        );
        // Spread the change over every phase of the 200 ms poll.
        thread::sleep(Duration::from_millis(500 + (trial * 73) % 200));
        canvas.patch(200 + trial as i32 * 20, 300);
        let changed = Instant::now();
        let result = tool_result(client.response(id, RPC_TIMEOUT));
        delays.push(changed.elapsed().as_millis());
        assert_eq!(json_text(&result)["outcome"], "satisfied");
        let bytes = image_bytes(&result);
        let (width, height, _) = decode(&bytes);
        crop = (width, height, bytes.len());
    }
    delays.sort_unstable();
    println!(
        "change to result, {} trials: median {} ms, p90 {} ms, max {} ms",
        delays.len(),
        delays[delays.len() / 2],
        delays[delays.len() * 9 / 10],
        delays[delays.len() - 1]
    );

    for (name, max_edge) in [
        ("full", None),
        ("max_edge 1280", Some(1280)),
        ("max_edge 800", Some(800)),
    ] {
        let mut worst: f64 = 0.0;
        let mut total = 0.0;
        let mut size = (0, 0, 0);
        let mut elapsed = Duration::ZERO;
        let mut inside = 0;
        PATCH_SIZE.store(12, Ordering::Release);
        for step in 0..20 {
            let (x, y) = (
                31 + step * 61 % (canvas.width - 60),
                47 + step * 97 % (canvas.height - 80),
            );
            canvas.patch(x, y);
            thread::sleep(Duration::from_millis(50));
            let started = Instant::now();
            let result = client.tool(
                "desktop_snapshot",
                json!({"target": target, "accessibility": false, "max_edge": max_edge}),
            );
            elapsed += started.elapsed();
            let bytes = image_bytes(&result);
            let found = locate_patch(&bytes, &json_text(&result)["capture"]);
            let dx = found.0 - f64::from(canvas.x + x) - 6.0;
            let dy = found.1 - f64::from(canvas.y + y) - 6.0;
            let error = dx.hypot(dy);
            inside += i32::from(dx.abs() < 6.0 && dy.abs() < 6.0);
            worst = worst.max(error);
            total += error;
            let (width, height, _) = decode(&bytes);
            size = (width, height, bytes.len());
        }
        PATCH_SIZE.store(PATCH, Ordering::Release);
        println!(
            "{name}: {}x{}, {} bytes, {} tokens, {} ms per call; 12 px target: {inside}/20 hit, mean error {:.2} px, worst {worst:.2} px",
            size.0,
            size.1,
            size.2,
            tokens(size.0, size.1),
            elapsed.as_millis() / 20,
            total / 20.0
        );
    }
    println!(
        "crop from desktop_wait_visual: {}x{}, {} bytes, {} tokens",
        crop.0,
        crop.1,
        crop.2,
        tokens(crop.0, crop.1)
    );

    // Small, because this part can run for minutes on a desktop in use.
    drop(canvas);
    let canvas = Canvas::show(300, 200);
    let target = canvas.target();
    let idle = Duration::from_secs(
        std::env::var("MCP_MEASURE_IDLE_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(60),
    );
    let started = Instant::now();
    let (mut wakes, mut frames, mut lit) = (0, 0, false);
    while started.elapsed() < idle {
        let left = (idle - started.elapsed()).as_millis().clamp(500, 15_000) as u64;
        let id = client.tool_request(
            "desktop_wait_visual",
            json!({"target": target, "until": "change", "timeout_ms": left,
                   "ignore": [canvas.clock_area()], "return": "none"}),
        );
        let ends = Instant::now() + Duration::from_millis(left);
        while Instant::now() < ends {
            thread::sleep(Duration::from_millis(500));
            lit = !lit;
            canvas.clock(lit);
        }
        let report = json_text(&tool_result(client.response(id, RPC_TIMEOUT)));
        frames += report["frames_checked"].as_u64().unwrap();
        if report["outcome"] != "timed_out" {
            wakes += 1;
            println!("woke: {report}");
        }
    }
    println!(
        "idle {} s with a ticking clock ignored: {wakes} false wakes, {frames} frames checked ({:.1} per second)",
        idle.as_secs(),
        frames as f64 / started.elapsed().as_secs_f64()
    );
}
