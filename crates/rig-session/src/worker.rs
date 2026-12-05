//! Non-blocking background worker for heavy audio engine operations (device open/close,
//! `.nam` model parsing, `.wav` IR decoding/resampling, and pedal chain rebuilds).

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{Receiver, Sender, unbounded};
use rig_core::ir::{DecodedIr, decode_ir_file, resample_ir};
use rig_core::metronome::MetronomeConfig;
use rig_core::rig::chain::RigParams;
use rig_core::rig::engine::{LiveRigEngine, LiveRigStartConfig, LiveRigStatus};
use rig_core::rig::pedals::PedalSpec;

pub enum WorkerTask {
    Start(LiveRigStartConfig),
    Stop,
    LoadModel(Option<PathBuf>),
    LoadIr(Option<PathBuf>),
    SetPedals(Vec<PedalSpec>),
}

pub enum WorkerEvent {
    Started(Result<Box<LiveRigStatus>, String>),
    Stopped,
    ModelLoaded {
        path: Option<PathBuf>,
        result: Result<(), String>,
    },
    IrLoaded {
        path: Option<PathBuf>,
        result: Result<(), String>,
    },
    PedalsUpdated(Result<(), String>),
}

pub struct RigController {
    engine: Arc<LiveRigEngine>,
    task_tx: Sender<WorkerTask>,
    event_rx: Receiver<WorkerEvent>,
}

impl Default for RigController {
    fn default() -> Self {
        Self::new()
    }
}

impl RigController {
    pub fn new() -> Self {
        let engine = Arc::new(LiveRigEngine::new());
        let (task_tx, task_rx) = unbounded::<WorkerTask>();
        let (event_tx, event_rx) = unbounded::<WorkerEvent>();

        let worker_engine = Arc::clone(&engine);
        thread::spawn(move || worker_loop(&worker_engine, &task_rx, &event_tx));

        Self {
            engine,
            task_tx,
            event_rx,
        }
    }

    pub fn start(&self, cfg: LiveRigStartConfig) {
        let _ = self.task_tx.send(WorkerTask::Start(cfg));
    }

    pub fn stop(&self) {
        let _ = self.task_tx.send(WorkerTask::Stop);
    }

    pub fn load_model(&self, path: Option<PathBuf>) {
        let _ = self.task_tx.send(WorkerTask::LoadModel(path));
    }

    pub fn load_ir(&self, path: Option<PathBuf>) {
        let _ = self.task_tx.send(WorkerTask::LoadIr(path));
    }

    pub fn set_pedals(&self, specs: Vec<PedalSpec>) {
        let _ = self.task_tx.send(WorkerTask::SetPedals(specs));
    }

    pub fn set_params(&self, params: RigParams) {
        let _ = self.engine.set_params(params);
    }

    pub fn set_input_channel(&self, channel: u32) {
        self.engine.set_input_channel(channel);
    }

    pub fn set_output_pair(&self, pair: u32) {
        self.engine.set_output_pair(pair);
    }

    pub fn set_output_open(&self, open: bool) {
        self.engine.set_output_open(open);
    }

    pub fn set_metronome(&self, config: MetronomeConfig) {
        let _ = self.engine.set_metronome(config);
    }

    pub fn set_tuner_active(&self, active: bool) {
        self.engine.set_tuner_active(active);
    }

    pub fn status(&self) -> LiveRigStatus {
        self.engine.status()
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

fn worker_loop(
    engine: &LiveRigEngine,
    task_rx: &Receiver<WorkerTask>,
    event_tx: &Sender<WorkerEvent>,
) {
    let mut cached_ir: Option<DecodedIr> = None;

    while let Ok(task) = task_rx.recv() {
        match task {
            WorkerTask::Start(cfg) => {
                let res = engine.start(cfg);
                if let Ok(ref st) = res {
                    // Auto-open output when a real audio interface is detected; keep muted for built-in mic safety.
                    if st.input_is_interface {
                        engine.set_output_open(true);
                    }
                    // If an IR was decoded before starting, resample it to the live device sample rate.
                    if let Some(ref ir) = cached_ir {
                        let target_sr = st.sample_rate.max(8_000);
                        let resampled = resample_ir(&ir.samples, ir.sample_rate, target_sr);
                        let _ = engine.set_ir(Some(resampled), f64::from(target_sr));
                    }
                }
                let _ = event_tx.send(WorkerEvent::Started(res.map(Box::new)));
            }
            WorkerTask::Stop => {
                engine.stop();
                let _ = event_tx.send(WorkerEvent::Stopped);
            }
            WorkerTask::LoadModel(path) => {
                let result = path.as_ref().map_or_else(
                    || engine.load_model(None),
                    |p| {
                        fs::read_to_string(p)
                            .map_err(|e| format!("Could not read {}: {e}", p.display()))
                            .and_then(|json| engine.load_model(Some(json)))
                    },
                );
                let _ = event_tx.send(WorkerEvent::ModelLoaded { path, result });
            }
            WorkerTask::LoadIr(path) => {
                let result = if let Some(p) = &path {
                    decode_ir_file(p).and_then(|decoded| {
                        let running_sr = engine.status().sample_rate;
                        let target_sr = if running_sr > 0 {
                            running_sr
                        } else {
                            decoded.sample_rate
                        };
                        let resampled =
                            resample_ir(&decoded.samples, decoded.sample_rate, target_sr);
                        cached_ir = Some(decoded);
                        engine.set_ir(Some(resampled), f64::from(target_sr))
                    })
                } else {
                    cached_ir = None;
                    engine.set_ir(None, 48_000.0)
                };
                let _ = event_tx.send(WorkerEvent::IrLoaded { path, result });
            }
            WorkerTask::SetPedals(specs) => {
                let result = engine.set_pedals(specs);
                let _ = event_tx.send(WorkerEvent::PedalsUpdated(result));
            }
        }
    }
}
