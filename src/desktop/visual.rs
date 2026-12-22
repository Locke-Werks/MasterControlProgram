//! `desktop_wait_visual`: watch pixels locally and return one image when they
//! change or settle, so the model does not have to poll with screenshots.

use super::observation::{
    add_region, compare, compatible, copy_pixels, union, FrameStore, Reference, TILE,
};
use super::watch_mark::{visible_marks, WatchMark};
use super::*;
use crate::win32::display::Rect;
use crate::win32::screen::{CaptureBusy, CaptureFrame, CaptureIdentity, CaptureMetadata};
use std::collections::BTreeSet;

pub(crate) const DEFAULT_TIMEOUT_MS: u64 = 10_000;
/// Time after the caller's deadline for the last capture and its encoding.
pub(crate) const GRACE_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
const POLL: Duration = Duration::from_millis(200);
/// Shortest pause between polls, during which other captures can run.
const MIN_GAP: Duration = Duration::from_millis(50);
const RETRY: Duration = Duration::from_millis(25);
const FINAL_RETRIES: Duration = Duration::from_secs(2);
const DEFAULT_QUIET_MS: u64 = 600;
const DEFAULT_MAX_EDGE: u32 = 1280;
const MAX_IGNORED: usize = 32;
/// Changes closer together than this belong to one crop.
const CLUSTER_GAP: i64 = 48;
const CROP_PADDING: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VisualCondition {
    Change,
    Settled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReturnImage {
    #[default]
    Crop,
    Full,
    None,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
pub(crate) struct VisualWaitInput {
    #[schemars(description = "What to watch, as in desktop_snapshot (default: desktop).")]
    pub target: Option<SnapshotTarget>,
    #[schemars(
        description = "change: return at the first difference from the starting frame. settled: return once nothing has changed for quiet_ms."
    )]
    pub until: VisualCondition,
    #[schemars(description = "For settled: 100 to 10000 ms without a change (default 600).")]
    #[serde(default, deserialize_with = "crate::coerce::opt_num")]
    pub quiet_ms: Option<u64>,
    #[schemars(
        description = "snapshot_id from an earlier desktop_snapshot or desktop_wait_visual of the same target, used as the starting frame so a change between the calls is not missed. Default: the first frame of this wait."
    )]
    pub baseline_id: Option<String>,
    #[schemars(
        description = "Up to 32 rectangles to skip, in physical virtual-screen pixels, such as a clock or a spinner."
    )]
    pub ignore: Option<Vec<Rect>>,
    #[schemars(
        description = "Noise floor: fewer changed pixels than this is not a change (default 1)."
    )]
    #[serde(default, deserialize_with = "crate::coerce::opt_num")]
    pub min_changed_pixels: Option<u64>,
    #[schemars(
        description = "crop: the main changed area, or the whole target when nothing changed (default). full: the whole target. none: no image."
    )]
    #[serde(rename = "return")]
    pub return_image: Option<ReturnImage>,
    #[schemars(
        description = "Shrink the image so its longest edge is at most this many pixels (64 or more, default 1280). Mouse tools take physical pixels: x = origin_x + image_x / scale_x, y = origin_y + image_y / scale_y."
    )]
    #[serde(default, deserialize_with = "crate::coerce::opt_num")]
    pub max_edge: Option<u32>,
    #[schemars(description = "1 to 60000 ms (default 10000). A timeout returns the last frame.")]
    #[serde(default, deserialize_with = "crate::coerce::opt_num")]
    pub timeout_ms: Option<u64>,
    #[schemars(description = "Your own ID for this wait, to cancel it with desktop_cancel.")]
    pub operation_id: Option<String>,
    #[serde(default, deserialize_with = "crate::coerce::opt_num")]
    pub session_id: Option<u32>,
}

#[derive(Serialize)]
pub(crate) struct VisualWaitResult {
    pub operation_id: String,
    pub outcome: WaitOutcome,
    pub until: VisualCondition,
    /// Whether anything changed since the starting frame.
    pub changed: bool,
    /// Pixels in the most recent change. Absent when the target moved.
    pub changed_pixels: Option<u64>,
    pub regions: Vec<Rect>,
    pub regions_coalesced: bool,
    /// Changed regions the returned crop does not fully show.
    pub regions_outside_image: usize,
    pub target_moved: bool,
    pub frames_checked: u32,
    pub elapsed_ms: u64,
    pub image: &'static str,
    pub capture: Option<CaptureMetadata>,
    pub snapshot_id: Option<String>,
    /// Marks shown on screen during the wait. The areas under them were not
    /// compared.
    pub watching_marks: Vec<Rect>,
    pub error: Option<String>,
    #[serde(skip)]
    pub jpeg: Option<String>,
}

impl VisualWaitResult {
    pub fn empty(operation_id: String, until: VisualCondition) -> Self {
        Self {
            operation_id,
            outcome: WaitOutcome::Failed,
            until,
            changed: false,
            changed_pixels: None,
            regions: Vec::new(),
            regions_coalesced: false,
            regions_outside_image: 0,
            target_moved: false,
            frames_checked: 0,
            elapsed_ms: 0,
            image: "none",
            capture: None,
            snapshot_id: None,
            watching_marks: Vec::new(),
            error: None,
            jpeg: None,
        }
    }
}

/// Holds one reference frame's share of the frame limits.
struct Reservation<'a> {
    store: &'a Mutex<FrameStore>,
    bytes: Option<usize>,
}

impl<'a> Reservation<'a> {
    fn new(store: &'a Mutex<FrameStore>) -> Self {
        Self { store, bytes: None }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'a, FrameStore>> {
        self.store
            .lock()
            .map_err(|_| anyhow::anyhow!("Capture baseline cache poisoned"))
    }

    fn resize(&mut self, bytes: usize) -> Result<()> {
        if self.bytes == Some(bytes) {
            return Ok(());
        }
        let mut store = self.lock()?;
        if let Some(held) = self.bytes.take() {
            store.release(held);
        }
        store.reserve(bytes)?;
        self.bytes = Some(bytes);
        Ok(())
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let (Some(held), Ok(mut store)) = (self.bytes, self.store.lock()) {
            store.release(held);
        }
    }
}

/// The condition, separate from capturing so it can be tested without a screen.
struct Watch {
    until: VisualCondition,
    quiet: Duration,
    min_changed_pixels: u64,
    ignore: Vec<Rect>,
    reference: Option<Reference>,
    /// Every mark seen so far, because one that disappears is not a change
    /// either.
    marks: Vec<Rect>,
    quiet_since: Option<Instant>,
    changed_pixels: Option<u64>,
    moved: bool,
    /// Changed tiles as (row, column) within `bounds`. Repeated changes in one
    /// place stay one entry however long the wait lasts.
    tiles: BTreeSet<(u32, u32)>,
    bounds: Option<Rect>,
}

impl Watch {
    fn observe(
        &mut self,
        frame: &CaptureFrame,
        marks: &[Rect],
        now: Instant,
        operation: &Operation,
    ) -> Result<bool> {
        for mark in marks {
            if !self.marks.contains(mark) {
                self.marks.push(*mark);
            }
        }
        let bounds = frame.metadata.physical_bounds;
        if self.bounds != Some(bounds) {
            self.tiles.clear();
            self.bounds = Some(bounds);
        }
        let quiet_since = *self.quiet_since.get_or_insert(now);
        let Some(reference) = &self.reference else {
            self.remember(frame)?;
            return Ok(false);
        };
        let changed = if compatible(&reference.metadata, &frame.metadata) {
            let ignored: Vec<Rect> = self
                .ignore
                .iter()
                .chain(&self.marks)
                .chain(&reference.ignored)
                .copied()
                .collect();
            let (pixels, regions, _) =
                compare(&reference.bgra, &frame.bgra, bounds, &ignored, operation)?;
            let changed = pixels >= self.min_changed_pixels;
            if changed {
                self.changed_pixels = Some(pixels);
                for region in regions {
                    self.add_tiles(bounds, region);
                }
            }
            changed
        } else if same_subject(&reference.metadata, &frame.metadata) {
            self.moved = true;
            self.changed_pixels = None;
            self.add_tiles(bounds, bounds);
            true
        } else {
            bail!("baseline_id belongs to a different target; nothing was watched");
        };
        match self.until {
            VisualCondition::Change => Ok(changed),
            VisualCondition::Settled if changed => {
                self.remember(frame)?;
                self.quiet_since = Some(now);
                Ok(false)
            }
            VisualCondition::Settled => {
                Ok(now.saturating_duration_since(quiet_since) >= self.quiet)
            }
        }
    }

    fn remember(&mut self, frame: &CaptureFrame) -> Result<()> {
        self.reference = None;
        self.reference = Some(Reference {
            metadata: frame.metadata.clone(),
            bgra: copy_pixels(&frame.bgra)?,
            ignored: Vec::new(),
        });
        Ok(())
    }

    fn add_tiles(&mut self, bounds: Rect, region: Rect) {
        let left = (i64::from(region.x) - i64::from(bounds.x)) as u32;
        let top = (i64::from(region.y) - i64::from(bounds.y)) as u32;
        for row in top / TILE..(top + region.height).div_ceil(TILE) {
            for column in left / TILE..(left + region.width).div_ceil(TILE) {
                self.tiles.insert((row, column));
            }
        }
    }

    fn regions(&self) -> (Vec<Rect>, bool) {
        let mut regions = Vec::new();
        let mut coalesced = false;
        let Some(bounds) = self.bounds else {
            return (regions, coalesced);
        };
        let mut tiles = self.tiles.iter().copied().peekable();
        while let Some((row, first)) = tiles.next() {
            let mut end = first + 1;
            while tiles.next_if_eq(&(row, end)).is_some() {
                end += 1;
            }
            let (left, top) = (first * TILE, row * TILE);
            add_region(
                &mut regions,
                Rect {
                    x: (i64::from(bounds.x) + i64::from(left)) as i32,
                    y: (i64::from(bounds.y) + i64::from(top)) as i32,
                    width: (end * TILE).min(bounds.width) - left,
                    height: (top + TILE).min(bounds.height) - top,
                },
                &mut coalesced,
            );
        }
        (regions, coalesced)
    }
}

/// Whether two frames show the same thing after a move, resize or monitor
/// change, which is then itself a change. A different region is not.
fn same_subject(previous: &CaptureMetadata, current: &CaptureMetadata) -> bool {
    previous.target == current.target
        && previous.session.session_id == current.session.session_id
        && previous.session.desktop == current.session.desktop
        && (previous.target != CaptureIdentity::Region
            || previous.requested_bounds == current.requested_bounds)
}

/// The main group of nearby changes, padded, and how many regions it leaves
/// out. Boxing every change together would turn a click plus a clock tick into
/// most of the screen.
fn crop_area(regions: &[Rect], bounds: Rect) -> Option<(Rect, usize)> {
    let area = |rect: &Rect| u64::from(rect.width) * u64::from(rect.height);
    let near = |a: &Rect, b: &Rect| {
        i64::from(a.x) - CLUSTER_GAP <= b.right()
            && i64::from(b.x) - CLUSTER_GAP <= a.right()
            && i64::from(a.y) - CLUSTER_GAP <= b.bottom()
            && i64::from(b.y) - CLUSTER_GAP <= a.bottom()
    };
    let mut groups: Vec<(Rect, u64)> = Vec::new();
    for region in regions {
        let mut group = (*region, area(region));
        while let Some(index) = groups.iter().position(|(other, _)| near(other, &group.0)) {
            let (other, changed) = groups.swap_remove(index);
            group = (union(group.0, other), group.1 + changed);
        }
        groups.push(group);
    }
    let (main, _) = groups.into_iter().max_by_key(|(_, changed)| *changed)?;
    let left = (i64::from(main.x) - i64::from(CROP_PADDING)).max(i64::from(bounds.x));
    let top = (i64::from(main.y) - i64::from(CROP_PADDING)).max(i64::from(bounds.y));
    let right = (main.right() + i64::from(CROP_PADDING)).min(bounds.right());
    let bottom = (main.bottom() + i64::from(CROP_PADDING)).min(bounds.bottom());
    let crop = Rect {
        x: left as i32,
        y: top as i32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    };
    let outside = regions
        .iter()
        .filter(|region| region.intersect(&crop) != Some(**region))
        .count();
    Some((crop, outside))
}

impl Desktop {
    pub fn wait_visual(&self, input: VisualWaitInput) -> Result<VisualWaitResult> {
        let timeout_ms = input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
            bail!("timeout_ms must be in 1..={MAX_TIMEOUT_MS}");
        }
        let quiet_ms = input.quiet_ms.unwrap_or(DEFAULT_QUIET_MS);
        if !(100..=10_000).contains(&quiet_ms) {
            bail!("quiet_ms must be in 100..=10000");
        }
        if input.until == VisualCondition::Settled && quiet_ms >= timeout_ms {
            bail!("timeout_ms must be longer than quiet_ms ({quiet_ms})");
        }
        let ignore = input.ignore.unwrap_or_default();
        if ignore.len() > MAX_IGNORED {
            bail!("ignore takes at most {MAX_IGNORED} rectangles");
        }
        for area in &ignore {
            area.validate().context("Invalid ignore rectangle")?;
        }
        let min_changed_pixels = input.min_changed_pixels.unwrap_or(1);
        if min_changed_pixels == 0 {
            bail!("min_changed_pixels must be at least 1");
        }
        if input
            .baseline_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 128)
        {
            bail!("baseline_id must contain 1..=128 bytes");
        }
        let max_edge = input.max_edge.unwrap_or(DEFAULT_MAX_EDGE);
        screen::validate_max_edge(Some(max_edge))?;
        require_session(input.session_id)?;
        let operation = self
            .operations
            .start(input.operation_id, timeout_ms + GRACE_MS)?;
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let target = input.target.unwrap_or_default();

        let mut result = VisualWaitResult::empty(operation.id.clone(), input.until);
        let mut watch = Watch {
            until: input.until,
            quiet: Duration::from_millis(quiet_ms),
            min_changed_pixels,
            ignore,
            reference: None,
            marks: Vec::new(),
            quiet_since: None,
            changed_pixels: None,
            moved: false,
            tiles: BTreeSet::new(),
            bounds: None,
        };
        let return_image = input.return_image.unwrap_or_default();
        let watched = (|| -> Result<()> {
            if let Some(id) = &input.baseline_id {
                let reference = self
                    .frames
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Capture baseline cache poisoned"))?
                    .reference(id)?
                    .context("The baseline expired, was evicted, was not retained, or belongs to another connection; nothing was watched")?;
                watch.reference = Some(reference);
            }
            let mut reservation = Reservation::new(&self.frames);
            let geometry = display::geometry()?;
            let bounds = match self.resolve_target(&target)?.0 {
                screen::CaptureSource::Desktop => geometry.virtual_screen,
                screen::CaptureSource::Monitor(index) => {
                    geometry
                        .monitors
                        .iter()
                        .find(|monitor| monitor.index == index)
                        .context("Requested monitor is unavailable")?
                        .bounds
                }
                screen::CaptureSource::Region(bounds) => bounds,
                screen::CaptureSource::Window(window) => window.bounds,
            };
            bounds.validate()?;
            let mark = WatchMark::show(&geometry, bounds)?;
            let _glow = crate::overlay::hide_for_wait(operation.remaining())?;
            loop {
                operation.check()?;
                if !mark.is_visible() {
                    bail!("The watching mark was removed, so the wait stopped");
                }
                let started = Instant::now();
                // Read on both sides of the capture, so a mark that comes or
                // goes around it is known either way.
                let mut marks = visible_marks();
                let Some(frame) = self.poll(&target, &operation)? else {
                    if started >= deadline + FINAL_RETRIES {
                        result.outcome = WaitOutcome::TimedOut;
                        result.error = Some("No final frame: another capture or OCR kept the image buffer, or the window kept moving.".into());
                        return Ok(());
                    }
                    operation.wait(RETRY)?;
                    continue;
                };
                marks.extend(visible_marks());
                result.frames_checked += 1;
                reservation.resize(frame.bgra.len())?;
                let satisfied = watch.observe(&frame, &marks, started, &operation)?;
                if satisfied || started >= deadline {
                    result.outcome = if satisfied {
                        WaitOutcome::Satisfied
                    } else {
                        WaitOutcome::TimedOut
                    };
                    // The reference is no longer needed; its share of the
                    // limits can hold the final frame instead.
                    watch.reference = None;
                    drop(reservation);
                    return self.finish(
                        &frame,
                        &watch,
                        return_image,
                        max_edge,
                        &operation,
                        &mut result,
                    );
                }
                drop(frame);
                let mut next = started + POLL;
                if let (VisualCondition::Settled, Some(since)) = (watch.until, watch.quiet_since) {
                    next = next.min(since + watch.quiet);
                }
                let next = next.max(Instant::now() + MIN_GAP).min(deadline);
                operation.wait(next.saturating_duration_since(Instant::now()))?;
            }
        })();
        if let Err(error) = watched {
            result.outcome = operation.stopped_outcome();
            result.error = Some(format!("{error:#}"));
        }
        (result.regions, result.regions_coalesced) = watch.regions();
        result.changed = !watch.tiles.is_empty();
        result.changed_pixels = watch.changed_pixels;
        result.target_moved = watch.moved;
        result.watching_marks = watch.marks;
        result.elapsed_ms = operation.elapsed_ms();
        Ok(result)
    }

    /// One frame, or none when this poll has to be repeated: another capture
    /// held the buffer, or the window moved while it was being read.
    fn poll(&self, target: &SnapshotTarget, operation: &Operation) -> Result<Option<CaptureFrame>> {
        let (source, window) = self.resolve_target(target)?;
        let frame = match screen::capture_poll(source, operation) {
            Ok(frame) => frame,
            Err(error) if error.is::<CaptureBusy>() => return Ok(None),
            Err(error) => return Err(error),
        };
        match window {
            Some(window) if !self.window_unchanged(&window)? => Ok(None),
            _ => Ok(Some(frame)),
        }
    }

    fn finish(
        &self,
        frame: &CaptureFrame,
        watch: &Watch,
        return_image: ReturnImage,
        max_edge: u32,
        operation: &Operation,
        result: &mut VisualWaitResult,
    ) -> Result<()> {
        let bounds = frame.metadata.physical_bounds;
        let crop = match return_image {
            ReturnImage::None => {
                result.capture = Some(frame.metadata.clone());
                None
            }
            ReturnImage::Full => Some((bounds, 0)),
            ReturnImage::Crop => Some(crop_area(&watch.regions().0, bounds).unwrap_or((bounds, 0))),
        };
        if let Some((area, outside)) = crop {
            let image = frame.encode_area(area, Some(max_edge), operation)?;
            result.image = if area == bounds { "full" } else { "crop" };
            result.regions_outside_image = outside;
            result.capture = Some(image.metadata);
            result.jpeg = Some(image.base64_jpeg);
        }
        result.snapshot_id = self
            .frames
            .lock()
            .map_err(|_| anyhow::anyhow!("Capture baseline cache poisoned"))?
            .retain(frame, watch.marks.clone())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect {
        x: -100,
        y: 50,
        width: 128,
        height: 64,
    };

    fn watch(until: VisualCondition) -> Watch {
        Watch {
            until,
            quiet: Duration::from_millis(500),
            min_changed_pixels: 1,
            ignore: Vec::new(),
            reference: None,
            marks: Vec::new(),
            quiet_since: None,
            changed_pixels: None,
            moved: false,
            tiles: BTreeSet::new(),
            bounds: None,
        }
    }

    /// A black frame with white pixels at the given offsets.
    fn frame(bounds: Rect, pixels: &[(usize, usize)]) -> CaptureFrame {
        let mut bgra = vec![0; bounds.width as usize * bounds.height as usize * 4];
        for (x, y) in pixels {
            let index = (y * bounds.width as usize + x) * 4;
            bgra[index..index + 3].fill(255);
        }
        CaptureFrame::fixture(bounds, bgra)
    }

    fn operation() -> Operation {
        Operation::new(60_000).unwrap()
    }

    #[test]
    fn change_is_measured_from_the_first_frame() {
        let (mut watch, start, op) = (watch(VisualCondition::Change), Instant::now(), operation());
        assert!(!watch.observe(&frame(BOUNDS, &[]), &[], start, &op).unwrap());
        assert!(!watch.observe(&frame(BOUNDS, &[]), &[], start, &op).unwrap());
        assert!(watch
            .observe(&frame(BOUNDS, &[(40, 5)]), &[], start, &op)
            .unwrap());
        assert_eq!(watch.changed_pixels, Some(1));
        assert_eq!(
            watch.regions().0,
            [Rect {
                x: -68,
                y: 50,
                width: 32,
                height: 32
            }]
        );
    }

    #[test]
    fn settled_restarts_its_quiet_period_at_every_change() {
        let (mut watch, start, op) = (watch(VisualCondition::Settled), Instant::now(), operation());
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!watch.observe(&frame(BOUNDS, &[]), &[], at(0), &op).unwrap());
        let moved = frame(BOUNDS, &[(1, 1)]);
        assert!(!watch.observe(&moved, &[], at(400), &op).unwrap());
        assert!(!watch.observe(&moved, &[], at(800), &op).unwrap());
        assert!(watch.observe(&moved, &[], at(900), &op).unwrap());
        assert!(!watch.tiles.is_empty());
    }

    #[test]
    fn a_repeating_change_does_not_grow_the_region_list() {
        let (mut watch, start, op) = (watch(VisualCondition::Settled), Instant::now(), operation());
        for step in 0..600 {
            let pixels: &[(usize, usize)] = if step % 2 == 0 { &[] } else { &[(1, 1)] };
            watch
                .observe(&frame(BOUNDS, pixels), &[], start, &op)
                .unwrap();
        }
        assert_eq!(watch.regions().0.len(), 1);
    }

    #[test]
    fn ignored_areas_marks_and_noise_do_not_wake_the_wait() {
        let (start, op) = (Instant::now(), operation());
        let area = Rect {
            x: BOUNDS.x + 10,
            y: BOUNDS.y + 10,
            width: 2,
            height: 1,
        };
        let changed = frame(BOUNDS, &[(10, 10), (11, 10)]);

        let mut ignoring = watch(VisualCondition::Change);
        ignoring.ignore = vec![area];
        ignoring
            .observe(&frame(BOUNDS, &[]), &[], start, &op)
            .unwrap();
        assert!(!ignoring.observe(&changed, &[], start, &op).unwrap());
        assert!(ignoring
            .observe(&frame(BOUNDS, &[(12, 10)]), &[], start, &op)
            .unwrap());

        // A mark that has gone again is still not a change.
        let mut marked = watch(VisualCondition::Change);
        marked.observe(&changed, &[area], start, &op).unwrap();
        assert!(!marked
            .observe(&frame(BOUNDS, &[]), &[], start, &op)
            .unwrap());

        let mut noisy = watch(VisualCondition::Change);
        noisy.min_changed_pixels = 3;
        noisy.observe(&frame(BOUNDS, &[]), &[], start, &op).unwrap();
        assert!(!noisy.observe(&changed, &[], start, &op).unwrap());
        assert!(noisy
            .observe(&frame(BOUNDS, &[(1, 1), (2, 1), (3, 1)]), &[], start, &op)
            .unwrap());
    }

    #[test]
    fn drift_below_the_noise_floor_adds_up() {
        let (mut watch, start, op) = (watch(VisualCondition::Settled), Instant::now(), operation());
        watch.min_changed_pixels = 3;
        let at = |ms| start + Duration::from_millis(ms);
        watch.observe(&frame(BOUNDS, &[]), &[], at(0), &op).unwrap();
        watch
            .observe(&frame(BOUNDS, &[(1, 1), (2, 1)]), &[], at(200), &op)
            .unwrap();
        assert!(watch.tiles.is_empty());
        watch
            .observe(&frame(BOUNDS, &[(1, 1), (2, 1), (3, 1)]), &[], at(400), &op)
            .unwrap();
        assert!(!watch.tiles.is_empty());
    }

    #[test]
    fn a_resized_target_changed_but_another_region_is_a_wrong_baseline() {
        let (start, op) = (Instant::now(), operation());
        let larger = Rect {
            width: 160,
            ..BOUNDS
        };
        let mut desktop = watch(VisualCondition::Change);
        let mut before = frame(BOUNDS, &[]);
        before.metadata.target = CaptureIdentity::Desktop;
        let mut after = frame(larger, &[]);
        after.metadata.target = CaptureIdentity::Desktop;
        desktop.observe(&before, &[], start, &op).unwrap();
        assert!(desktop.observe(&after, &[], start, &op).unwrap());
        assert!(desktop.moved);
        assert_eq!(desktop.regions().0, [larger]);

        let mut region = watch(VisualCondition::Change);
        region
            .observe(&frame(BOUNDS, &[]), &[], start, &op)
            .unwrap();
        assert!(region
            .observe(&frame(larger, &[]), &[], start, &op)
            .is_err());
    }

    #[test]
    fn the_crop_shows_the_main_change_and_counts_the_rest() {
        let bounds = Rect {
            x: 0,
            y: 0,
            width: 2000,
            height: 1000,
        };
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let dialog = [rect(320, 320, 320, 64), rect(320, 416, 320, 64)];
        let clock = rect(1952, 960, 32, 32);
        let (crop, outside) = crop_area(&[dialog[0], clock, dialog[1]], bounds).unwrap();
        assert_eq!(crop, rect(288, 288, 384, 224));
        assert_eq!(outside, 1);
        let (crop, outside) = crop_area(&[clock], bounds).unwrap();
        assert_eq!(crop, rect(1920, 928, 80, 72));
        assert_eq!(outside, 0);
        assert!(crop_area(&[], bounds).is_none());
    }
}
