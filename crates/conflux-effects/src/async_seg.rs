//! Deadline-bounded adaptive asynchronous segmentation worker.
//!
//! Guarantees smooth **30 fps** outgoing video even on CPU fallback (`--no-hw-accel`), 1080p
//! cameras, or transient GPU/CPU load spikes — while keeping **zero frame lag** whenever
//! inference completes within the frame budget (e.g. Vulkan GPU at 720p):
//! - On frame 0 (cold startup, no cached mask yet), waits for the initial mask so startup never
//!   flashes an unsegmented frame.
//! - On subsequent frames, submits the latest frame into a 1-slot overwrite mailbox (dropping
//!   obsolete queued frames so latency never piles up) and waits up to `deadline`.
//!   - If the worker completes the current frame in time -> exact frame-matched mask
//!     (`is_stale = false`, full RVM `fgr` decontamination enabled, zero lag!).
//!   - If the deadline expires -> immediately reuses the latest completed mask
//!     (`is_stale = true`, stale RVM `fgr` disabled to prevent ghosting, lightweight RGB Joint
//!     Bilateral edge snap enabled to lock onto current-frame motion).
//! - **Single-thread `tract-wgpu` ownership:** All `tract-wgpu` plan compilation, `DeviceTensor`
//!   allocations, `plan.run()` dispatches, and `WgpuQueue::flush()` calls run exclusively on one
//!   process-wide `"conflux-wgpu-seg"` thread. This guarantees `tract-wgpu`'s thread-local
//!   `WGPU_QUEUE` uniform buffer and process-wide `BindGroup` cache stay 100% consistent across
//!   calls and tests, while ping-pong ingest slots (`0` vs `1`) prevent the GStreamer thread from
//!   ever overwriting an in-flight input tensor.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tract_gpu::tensor::DeviceTensor;
use tract_onnx::prelude::{DatumType, Tensor};

use super::segmenter::{
    BALANCED_H, BALANCED_W, FAST_H, FAST_W, GpuInferenceOutput, LoadedBinarySegModel, RVM_H, RVM_W,
    RvmSession, SegmentationQuality,
};

/// Default per-frame deadline for waiting on fresh inference before reusing the latest mask
/// (~24 ms leaves ~9 ms of a 33.3 ms 30 fps frame budget for compositing & encoding).
pub(super) const DEFAULT_GPU_DEADLINE: Duration = Duration::from_millis(24);
/// CPU fallback deadline (~20 ms leaves ~13 ms for CPU Guided Filter + blur/blend to hold 30 fps).
pub(super) const DEFAULT_CPU_DEADLINE: Duration = Duration::from_millis(20);

/// Input tensor layout resolved on the GPU worker thread for a given segmentation quality:
/// `(effective_quality, mask_w, mask_h, is_nchw, is_f16, norm_neg1_1)`.
pub(super) type GpuInputSpec = (SegmentationQuality, usize, usize, bool, bool, bool);

pub(super) struct CpuSegResult {
    pub(super) mask: Vec<f32>,
    pub(super) mask_w: usize,
    pub(super) mask_h: usize,
    pub(super) is_rvm: bool,
    pub(super) decontam_fg_rgba: Option<Vec<u8>>,
}

// ================================================================================================
// Process-wide single-thread GPU segmentation actor ("conflux-wgpu-seg")
// ================================================================================================

enum GpuControlReq {
    QuerySpec(SegmentationQuality, mpsc::Sender<Option<GpuInputSpec>>),
    AllocTensor(DatumType, [usize; 4], mpsc::Sender<Option<DeviceTensor>>),
    DropSession(u64),
}

struct PendingGpuJob {
    frame_id: u64,
    slot: usize,
    src_tensor: Tensor,
    quality: SegmentationQuality,
    need_decontam_fg: bool,
}

#[derive(Default)]
struct GpuSessionState {
    pending: Option<PendingGpuJob>,
    latest: Option<(u64, Arc<GpuInferenceOutput>)>,
    last_completed_frame_id: u64,
}

struct GpuActorState {
    control: VecDeque<GpuControlReq>,
    ready_sessions: VecDeque<u64>,
    sessions: HashMap<u64, GpuSessionState>,
    in_flight: Option<(u64, usize)>,
    worker_dead: bool,
}

struct GpuSegActor {
    shared: Arc<(Mutex<GpuActorState>, Condvar)>,
}

static SHARED_GPU_ACTOR: OnceLock<GpuSegActor> = OnceLock::new();

impl GpuSegActor {
    fn get() -> &'static Self {
        SHARED_GPU_ACTOR.get_or_init(|| {
            let shared = Arc::new((
                Mutex::new(GpuActorState {
                    control: VecDeque::new(),
                    ready_sessions: VecDeque::new(),
                    sessions: HashMap::new(),
                    in_flight: None,
                    worker_dead: false,
                }),
                Condvar::new(),
            ));
            let bg = Arc::clone(&shared);
            if let Err(e) = thread::Builder::new()
                .name("conflux-wgpu-seg".into())
                .spawn(move || gpu_actor_loop(bg))
            {
                tracing::warn!(error = %e, "Failed to spawn GPU segmentation actor thread");
                if let Ok(mut st) = shared.0.lock() {
                    st.worker_dead = true;
                    shared.1.notify_all();
                }
            }
            Self { shared }
        })
    }

    fn query_spec(&self, requested: SegmentationQuality) -> Option<GpuInputSpec> {
        let (tx, rx) = mpsc::channel();
        {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().ok()?;
            if st.worker_dead {
                return None;
            }
            st.control
                .push_back(GpuControlReq::QuerySpec(requested, tx));
            cvar.notify_all();
        }
        rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
    }

    fn alloc_ingest_tensor(&self, dt: DatumType, shape: [usize; 4]) -> Option<DeviceTensor> {
        let (tx, rx) = mpsc::channel();
        {
            let (lock, cvar) = &*self.shared;
            let mut st = lock.lock().ok()?;
            if st.worker_dead {
                return None;
            }
            st.control
                .push_back(GpuControlReq::AllocTensor(dt, shape, tx));
            cvar.notify_all();
        }
        rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
    }

    fn claim_free_gpu_slot(&self, session_id: u64) -> usize {
        let Ok(mut st) = self.shared.0.lock() else {
            return 0;
        };
        let slot = if st.in_flight == Some((session_id, 0)) {
            1
        } else {
            0
        };
        // Clear any queued pending job referencing `slot` BEFORE unlocking so the GPU actor
        // cannot pop and start executing inference on `slot` while the GStreamer thread is
        // concurrently uploading a newer frame into `ingest_slots[slot]`.
        if let Some(sess) = st.sessions.get_mut(&session_id)
            && sess.pending.as_ref().is_some_and(|p| p.slot == slot)
        {
            sess.pending = None;
        }
        slot
    }

    fn invalidate_session(&self, session_id: u64) {
        if let Ok(mut st) = self.shared.0.lock()
            && let Some(sess) = st.sessions.get_mut(&session_id)
        {
            sess.latest = None;
        }
    }

    fn drop_session(&self, session_id: u64) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.sessions.remove(&session_id);
            st.control.push_back(GpuControlReq::DropSession(session_id));
            cvar.notify_all();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_and_wait(
        &self,
        session_id: u64,
        fid: u64,
        slot: usize,
        src_tensor: Tensor,
        quality: SegmentationQuality,
        need_decontam_fg: bool,
        deadline: Duration,
    ) -> Option<(Arc<GpuInferenceOutput>, bool)> {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().ok()?;
        if st.worker_dead {
            return None;
        }
        let worker_busy_on_session = st.in_flight.is_some_and(|(sid, _)| sid == session_id);
        let (was_queued, had_cached) = {
            let sess = st.sessions.entry(session_id).or_default();
            let was_queued = sess.pending.is_some();
            sess.pending = Some(PendingGpuJob {
                frame_id: fid,
                slot,
                src_tensor,
                quality,
                need_decontam_fg,
            });
            (was_queued, sess.latest.is_some())
        };
        if !was_queued {
            st.ready_sessions.push_back(session_id);
        }
        cvar.notify_all();

        // If this session already has a cached mask AND the GPU worker is still busy finishing an
        // earlier frame, don't burn `deadline` waiting on a newly-queued job that hasn't started yet;
        // return the latest mask immediately to hold 30+ fps with zero wasted stall.
        if !(had_cached && worker_busy_on_session) {
            let start = Instant::now();
            loop {
                let done = st
                    .sessions
                    .get(&session_id)
                    .is_none_or(|s| s.last_completed_frame_id >= fid);
                if done || st.worker_dead {
                    break;
                }
                let wait_budget = if had_cached {
                    deadline
                } else {
                    // Cold first frame: bounded wait so a wedged GPU driver falls back to CPU
                    // instead of deadlocking GStreamer / GTK4 teardown.
                    Duration::from_secs(5)
                };
                let elapsed = start.elapsed();
                if elapsed >= wait_budget {
                    break;
                }
                let wait = wait_budget.saturating_sub(elapsed);
                let (guard, timeout) = cvar.wait_timeout(st, wait).ok()?;
                st = guard;
                if timeout.timed_out() {
                    break;
                }
            }
        }
        let sess = st.sessions.get(&session_id)?;
        let (res_fid, out) = sess.latest.as_ref()?;
        Some((Arc::clone(out), *res_fid != fid))
    }
}

fn gpu_actor_loop(shared: Arc<(Mutex<GpuActorState>, Condvar)>) {
    struct GpuDeadGuard(Arc<(Mutex<GpuActorState>, Condvar)>);
    impl Drop for GpuDeadGuard {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.0;
            if let Ok(mut st) = lock.lock() {
                st.worker_dead = true;
                st.in_flight = None;
                st.control.clear();
                cvar.notify_all();
            }
        }
    }
    let _dead_guard = GpuDeadGuard(Arc::clone(&shared));
    let mut fast_model: Option<Arc<LoadedBinarySegModel>> = None;
    let mut balanced_model: Option<Arc<LoadedBinarySegModel>> = None;
    let mut rvm_sessions: HashMap<u64, (RvmSession, Option<SegmentationQuality>)> = HashMap::new();
    let mut gpu_jobs: u64 = 0;

    let (lock, cvar) = &*shared;
    loop {
        enum Work {
            Control(GpuControlReq),
            Job(u64, PendingGpuJob),
        }

        let work = {
            let Ok(mut st) = lock.lock() else { return };
            loop {
                if let Some(ctrl) = st.control.pop_front() {
                    break Work::Control(ctrl);
                }
                let mut picked = None;
                while let Some(sid) = st.ready_sessions.pop_front() {
                    if let Some(sess) = st.sessions.get_mut(&sid)
                        && let Some(job) = sess.pending.take()
                    {
                        st.in_flight = Some((sid, job.slot));
                        picked = Some((sid, job));
                        break;
                    }
                }
                if let Some((sid, job)) = picked {
                    break Work::Job(sid, job);
                }
                st = match cvar.wait(st) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };

        match work {
            Work::Control(GpuControlReq::QuerySpec(req, tx)) => {
                let spec = LoadedBinarySegModel::gpu_input_spec(req);
                let _ = tx.send(spec);
            }
            Work::Control(GpuControlReq::AllocTensor(dt, shape, tx)) => {
                let tensor = DeviceTensor::uninitialized_dt(dt, &shape).ok();
                let _ = tx.send(tensor);
            }
            Work::Control(GpuControlReq::DropSession(sid)) => {
                rvm_sessions.remove(&sid);
            }
            Work::Job(sid, job) => {
                let (rvm, last_q) = rvm_sessions
                    .entry(sid)
                    .or_insert_with(|| (RvmSession::new(), None));
                let res = run_gpu_job(
                    job.src_tensor,
                    job.quality,
                    job.need_decontam_fg,
                    &mut fast_model,
                    &mut balanced_model,
                    rvm,
                    last_q,
                );
                gpu_jobs = gpu_jobs.wrapping_add(1);
                // Periodically trim tract-wgpu's bind-group cache on its single owning thread.
                if gpu_jobs.is_multiple_of(64) {
                    let _ = tract_wgpu::with_wgpu_queue(|q| q.flush());
                }
                if let Ok(mut st) = lock.lock() {
                    st.in_flight = None;
                    if let Some(sess) = st.sessions.get_mut(&sid) {
                        sess.last_completed_frame_id =
                            sess.last_completed_frame_id.max(job.frame_id);
                        if let Some(out) = res {
                            sess.latest = Some((job.frame_id, Arc::new(out)));
                        }
                    }
                    cvar.notify_all();
                }
            }
        }
    }
}

fn run_gpu_job(
    src_tensor: Tensor,
    quality: SegmentationQuality,
    need_decontam_fg: bool,
    fast_model: &mut Option<Arc<LoadedBinarySegModel>>,
    balanced_model: &mut Option<Arc<LoadedBinarySegModel>>,
    rvm_session: &mut RvmSession,
    last_quality: &mut Option<SegmentationQuality>,
) -> Option<GpuInferenceOutput> {
    match quality {
        SegmentationQuality::UltraRvm => {
            if *last_quality != Some(SegmentationQuality::UltraRvm) {
                rvm_session.reset_states();
            }
            if let Some(out) = rvm_session.infer_gpu_tensor(src_tensor, need_decontam_fg) {
                *last_quality = Some(SegmentationQuality::UltraRvm);
                return Some(out);
            }
            None
        }
        SegmentationQuality::Balanced => {
            if balanced_model.is_none() {
                *balanced_model = LoadedBinarySegModel::shared_balanced();
            }
            let out = balanced_model.as_ref()?.infer_gpu_tensor(src_tensor)?;
            *last_quality = Some(SegmentationQuality::Balanced);
            Some(out)
        }
        SegmentationQuality::Fast => {
            if fast_model.is_none() {
                *fast_model = LoadedBinarySegModel::shared_fast();
            }
            let out = fast_model.as_ref()?.infer_gpu_tensor(src_tensor)?;
            *last_quality = Some(SegmentationQuality::Fast);
            Some(out)
        }
    }
}

// ================================================================================================
// Per-processor CPU fallback worker ("conflux-cpu-seg")
// ================================================================================================

struct PendingCpuJob {
    frame_id: u64,
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    quality: SegmentationQuality,
    need_decontam_fg: bool,
}

struct CpuSharedState {
    pending: Option<PendingCpuJob>,
    spare_rgba: Vec<u8>,
    in_flight: bool,
    /// Exponentially-weighted moving average of CPU inference time (ms), used to avoid burning
    /// `deadline` on frames that cannot finish within the 30 fps frame budget.
    ewma_infer_ms: f32,
    latest: Option<(u64, Arc<CpuSegResult>)>,
    last_completed_frame_id: u64,
    stop: bool,
    worker_dead: bool,
}

struct CpuAsyncSegmenter {
    shared: Arc<(Mutex<CpuSharedState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl CpuAsyncSegmenter {
    fn spawn() -> Self {
        let shared = Arc::new((
            Mutex::new(CpuSharedState {
                pending: None,
                spare_rgba: Vec::new(),
                in_flight: false,
                ewma_infer_ms: 0.0,
                latest: None,
                last_completed_frame_id: 0,
                stop: false,
                worker_dead: false,
            }),
            Condvar::new(),
        ));
        let bg = Arc::clone(&shared);
        let handle = match thread::Builder::new()
            .name("conflux-cpu-seg".into())
            .spawn(move || cpu_worker_loop(bg))
        {
            Ok(h) => Some(h),
            Err(e) => {
                tracing::warn!(error = %e, "Failed to spawn CPU segmentation worker thread");
                if let Ok(mut st) = shared.0.lock() {
                    st.worker_dead = true;
                    shared.1.notify_all();
                }
                None
            }
        };
        Self { shared, handle }
    }

    fn invalidate(&self) {
        if let Ok(mut st) = self.shared.0.lock() {
            st.latest = None;
            st.ewma_infer_ms = 0.0;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_and_wait(
        &self,
        fid: u64,
        rgba: &[u8],
        width: usize,
        height: usize,
        quality: SegmentationQuality,
        need_decontam_fg: bool,
        deadline: Duration,
    ) -> Option<(Arc<CpuSegResult>, bool)> {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().ok()?;
        if st.stop || st.worker_dead {
            return None;
        }
        let had_cached = st.latest.is_some();
        let worker_busy = st.in_flight;
        let known_slow = st.ewma_infer_ms > deadline.as_secs_f32() * 1000.0;
        // Reuse an already-allocated frame buffer (from overwritten pending job or worker recycle)
        // to avoid multi-megabyte heap allocations at 30 fps.
        let mut buf = st
            .pending
            .take()
            .map(|p| p.rgba)
            .unwrap_or_else(|| std::mem::take(&mut st.spare_rgba));
        buf.resize(rgba.len(), 0);
        buf.copy_from_slice(rgba);
        st.pending = Some(PendingCpuJob {
            frame_id: fid,
            rgba: buf,
            width,
            height,
            quality,
            need_decontam_fg,
        });
        cvar.notify_one();

        // If the CPU worker is already busy or measured inference exceeds the 30 fps frame budget
        // (e.g. 720p CPU Balanced/RVM), don't burn `deadline` waiting — immediately reuse the
        // latest mask so the video sender holds 30+ fps while the worker refreshes asynchronously.
        if !(had_cached && (worker_busy || known_slow)) {
            let start = Instant::now();
            while st.last_completed_frame_id < fid {
                if st.stop || st.worker_dead {
                    break;
                }
                let wait_budget = if had_cached {
                    deadline
                } else {
                    Duration::from_secs(5)
                };
                let elapsed = start.elapsed();
                if elapsed >= wait_budget {
                    break;
                }
                let wait = wait_budget.saturating_sub(elapsed);
                let (guard, timeout) = cvar.wait_timeout(st, wait).ok()?;
                st = guard;
                if timeout.timed_out() {
                    break;
                }
            }
        }
        let (res_fid, out) = st.latest.as_ref()?;
        Some((Arc::clone(out), *res_fid != fid))
    }
}

impl Drop for CpuAsyncSegmenter {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut st) = lock.lock() {
            st.stop = true;
            st.pending = None;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn cpu_worker_loop(shared: Arc<(Mutex<CpuSharedState>, Condvar)>) {
    struct CpuDeadGuard(Arc<(Mutex<CpuSharedState>, Condvar)>);
    impl Drop for CpuDeadGuard {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.0;
            if let Ok(mut st) = lock.lock() {
                st.worker_dead = true;
                st.in_flight = false;
                cvar.notify_all();
            }
        }
    }
    let _dead_guard = CpuDeadGuard(Arc::clone(&shared));
    let mut fast_model: Option<Arc<LoadedBinarySegModel>> = None;
    let mut balanced_model: Option<Arc<LoadedBinarySegModel>> = None;
    let mut rvm_session = RvmSession::new();
    let mut last_quality: Option<SegmentationQuality> = None;
    let mut cpu_input = Vec::new();
    let mut cpu_mask = Vec::new();

    let (lock, cvar) = &*shared;
    loop {
        let job = {
            let Ok(mut st) = lock.lock() else { return };
            while st.pending.is_none() && !st.stop {
                st = match cvar.wait(st) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            if st.stop {
                return;
            }
            st.in_flight = true;
            st.pending.take().unwrap()
        };

        let t0 = Instant::now();
        let res = run_cpu_job(
            &job.rgba,
            job.width,
            job.height,
            job.quality,
            job.need_decontam_fg,
            &mut fast_model,
            &mut balanced_model,
            &mut rvm_session,
            &mut last_quality,
            &mut cpu_input,
            &mut cpu_mask,
        );
        let infer_ms = t0.elapsed().as_secs_f32() * 1000.0;

        if let Ok(mut st) = lock.lock() {
            st.in_flight = false;
            st.spare_rgba = job.rgba;
            st.ewma_infer_ms = if st.ewma_infer_ms <= 0.0 {
                infer_ms
            } else {
                st.ewma_infer_ms * 0.7 + infer_ms * 0.3
            };
            st.last_completed_frame_id = st.last_completed_frame_id.max(job.frame_id);
            if let Some(out) = res {
                st.latest = Some((job.frame_id, Arc::new(out)));
            }
            cvar.notify_all();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_cpu_job(
    rgba: &[u8],
    width: usize,
    height: usize,
    quality: SegmentationQuality,
    need_decontam_fg: bool,
    fast_model: &mut Option<Arc<LoadedBinarySegModel>>,
    balanced_model: &mut Option<Arc<LoadedBinarySegModel>>,
    rvm_session: &mut RvmSession,
    last_quality: &mut Option<SegmentationQuality>,
    input: &mut Vec<f32>,
    mask: &mut Vec<f32>,
) -> Option<CpuSegResult> {
    match quality {
        SegmentationQuality::UltraRvm => {
            if *last_quality != Some(SegmentationQuality::UltraRvm) {
                rvm_session.reset_states();
            }
            let (ok, _) =
                rvm_session.infer_frame(rgba, width, height, need_decontam_fg, input, mask);
            if ok {
                *last_quality = Some(SegmentationQuality::UltraRvm);
                return Some(CpuSegResult {
                    mask: mask.clone(),
                    mask_w: RVM_W,
                    mask_h: RVM_H,
                    is_rvm: true,
                    decontam_fg_rgba: rvm_session.decontam_fg_rgba().map(|s| s.to_vec()),
                });
            }
            if balanced_model.is_none() {
                *balanced_model = LoadedBinarySegModel::shared_balanced();
            }
            let (bok, _) = balanced_model
                .as_ref()?
                .infer_mask(rgba, width, height, input, mask);
            if bok {
                *last_quality = Some(SegmentationQuality::Balanced);
                Some(CpuSegResult {
                    mask: mask.clone(),
                    mask_w: BALANCED_W,
                    mask_h: BALANCED_H,
                    is_rvm: false,
                    decontam_fg_rgba: None,
                })
            } else {
                None
            }
        }
        SegmentationQuality::Balanced => {
            if balanced_model.is_none() {
                *balanced_model = LoadedBinarySegModel::shared_balanced();
            }
            let (ok, _) = balanced_model
                .as_ref()?
                .infer_mask(rgba, width, height, input, mask);
            if ok {
                *last_quality = Some(SegmentationQuality::Balanced);
                Some(CpuSegResult {
                    mask: mask.clone(),
                    mask_w: BALANCED_W,
                    mask_h: BALANCED_H,
                    is_rvm: false,
                    decontam_fg_rgba: None,
                })
            } else {
                None
            }
        }
        SegmentationQuality::Fast => {
            if fast_model.is_none() {
                *fast_model = LoadedBinarySegModel::shared_fast();
            }
            let (ok, _) = fast_model
                .as_ref()?
                .infer_mask(rgba, width, height, input, mask);
            if ok {
                *last_quality = Some(SegmentationQuality::Fast);
                Some(CpuSegResult {
                    mask: mask.clone(),
                    mask_w: FAST_W,
                    mask_h: FAST_H,
                    is_rvm: false,
                    decontam_fg_rgba: None,
                })
            } else {
                None
            }
        }
    }
}

// ================================================================================================
// Per-processor AsyncSegmenter handle
// ================================================================================================

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Per-[`super::BackgroundProcessor`] handle routing GPU jobs through the process-wide
/// `"conflux-wgpu-seg"` actor and CPU fallback jobs through a dedicated joinable worker thread.
pub(super) struct AsyncSegmenter {
    session_id: u64,
    used_gpu: bool,
    cached_gpu_spec: Option<(SegmentationQuality, GpuInputSpec)>,
    next_frame_id: u64,
    last_submit_at: Option<Instant>,
    frame_interval_ms_ema: f64,
    cpu_worker: Option<CpuAsyncSegmenter>,
}

impl AsyncSegmenter {
    pub(super) fn spawn() -> Self {
        Self {
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            used_gpu: false,
            cached_gpu_spec: None,
            next_frame_id: 0,
            last_submit_at: None,
            frame_interval_ms_ema: 33.3,
            cpu_worker: None,
        }
    }

    fn adaptive_deadline(&mut self, base_deadline: Duration) -> Duration {
        let now = Instant::now();
        if let Some(prev) = self.last_submit_at.replace(now) {
            let dt_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
            if (10.0..=250.0).contains(&dt_ms) {
                self.frame_interval_ms_ema = self.frame_interval_ms_ema * 0.8 + dt_ms * 0.2;
            }
        }
        // Adapt deadline to actual camera FPS (e.g. 15–20 fps webcams get up to 45 ms instead of
        // prematurely reusing stale masks at a hardcoded 30 fps 20 ms cutoff).
        let dyn_ms = (self.frame_interval_ms_ema * 0.65)
            .clamp(12.0, 45.0)
            .round() as u64;
        Duration::from_millis(dyn_ms.max(base_deadline.as_millis() as u64).min(45))
    }

    /// Resolves `(effective_quality, mask_w, mask_h, is_nchw, is_f16)` on the GPU actor thread
    /// (cached per `requested` quality to avoid per-frame round-trips).
    pub(super) fn query_gpu_spec(
        &mut self,
        requested: SegmentationQuality,
    ) -> Option<GpuInputSpec> {
        if let Some((q, spec)) = self.cached_gpu_spec
            && q == requested
        {
            return Some(spec);
        }
        let spec = GpuSegActor::get().query_spec(requested)?;
        self.used_gpu = true;
        self.cached_gpu_spec = Some((requested, spec));
        Some(spec)
    }

    /// Allocates a GPU-resident `DeviceTensor` on the `"conflux-wgpu-seg"` thread so the caller
    /// thread never instantiates a thread-local `tract-wgpu` `WGPU_QUEUE`.
    pub(super) fn alloc_ingest_tensor(
        &mut self,
        dt: DatumType,
        shape: [usize; 4],
    ) -> Option<DeviceTensor> {
        self.used_gpu = true;
        GpuSegActor::get().alloc_ingest_tensor(dt, shape)
    }

    /// Claims a GPU ingest slot (`0` or `1`) guaranteed NOT to be in use by an in-flight or
    /// queued worker job until the caller submits the uploaded tensor via `submit_gpu_and_wait`.
    pub(super) fn claim_free_gpu_slot(&self) -> usize {
        GpuSegActor::get().claim_free_gpu_slot(self.session_id)
    }

    /// Invalidates cached masks (e.g. when switching segmentation tier or resolution).
    pub(super) fn invalidate_cached_results(&mut self) {
        self.cached_gpu_spec = None;
        if self.used_gpu {
            GpuSegActor::get().invalidate_session(self.session_id);
        }
        if let Some(ref cpu) = self.cpu_worker {
            cpu.invalidate();
        }
    }

    /// Submits a GPU-ingested `src_tensor` (in `slot`) and waits up to `deadline` for the exact
    /// frame result. Returns `(output, is_stale)`.
    pub(super) fn submit_gpu_and_wait(
        &mut self,
        slot: usize,
        src_tensor: Tensor,
        quality: SegmentationQuality,
        need_decontam_fg: bool,
        deadline: Duration,
    ) -> Option<(Arc<GpuInferenceOutput>, bool)> {
        self.used_gpu = true;
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let eff_deadline = self.adaptive_deadline(deadline);
        GpuSegActor::get().submit_and_wait(
            self.session_id,
            self.next_frame_id,
            slot,
            src_tensor,
            quality,
            need_decontam_fg,
            eff_deadline,
        )
    }

    /// Submits a CPU RGBA frame and waits up to `deadline` for the exact frame result.
    /// Returns `(result, is_stale)`.
    pub(super) fn submit_cpu_and_wait(
        &mut self,
        rgba: &[u8],
        width: usize,
        height: usize,
        quality: SegmentationQuality,
        need_decontam_fg: bool,
        deadline: Duration,
    ) -> Option<(Arc<CpuSegResult>, bool)> {
        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let eff_deadline = self.adaptive_deadline(deadline);
        let worker = self.cpu_worker.get_or_insert_with(CpuAsyncSegmenter::spawn);
        worker.submit_and_wait(
            self.next_frame_id,
            rgba,
            width,
            height,
            quality,
            need_decontam_fg,
            eff_deadline,
        )
    }
}

impl Drop for AsyncSegmenter {
    fn drop(&mut self) {
        if self.used_gpu {
            GpuSegActor::get().drop_session(self.session_id);
        }
        self.cpu_worker = None;
    }
}
