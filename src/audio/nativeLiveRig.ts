import type { PedalboardConfig } from '../domain/pedalboard';
import { clampInputGateDb, clampTrimDb, DEFAULT_INPUT_GATE_DB } from './liveMonitorMath';
import { loadCabinetIrBytes, loadNamModelJson } from './namLibraryDb';
import { loadNativeAudioPrefs } from './nativeRhythmBridge';

/** Mirrors `LiveRigStatus` in `src-tauri/src/audio/rig/engine.rs`. */
export interface NativeRigStatus {
  running: boolean;
  driverId: string;
  inputDevice: string | null;
  outputDevice: string | null;
  inputIsInterface: boolean;
  sampleRate: number;
  bufferFrames: number;
  /** Total: interface round trip + cushion + resampling. */
  latencyMs: number;
  hardwareLatencyMs: number;
  cushionMs: number;
  resampleMs: number;
  inputPeak: number;
  inputChannel: number;
  inputChannels: number;
  inputChannelNames: string[];
  outputPair: number;
  outputChannels: number;
  outputChannelNames: string[];
  outputOpen: boolean;
  /** True while the front-of-chain input noise gate is actively clamping noise. */
  inputGateClamping?: boolean;
  modelLoaded: boolean;
  modelSampleRate: number | null;
  underruns: number;
  unsupportedPedals: string[];
}

/** Mirrors `PedalSpec` in `src-tauri/src/audio/rig/pedals.rs`. */
export interface NativePedalSpec {
  type: string;
  position: string;
  params: Record<string, number>;
}

/** Mirrors `RigParams` in `src-tauri/src/audio/rig/chain.rs`. */
export interface NativeRigParams {
  trimDb: number;
  inputGateDb: number;
  namEnabled: boolean;
  inputDb: number;
  outputDb: number;
  normalize: boolean;
  gateThresholdDb: number;
  eqEnabled: boolean;
  bass: number;
  mid: number;
  treble: number;
  cabEnabled: boolean;
  volume: number;
}

export interface LiveRigDriverOption {
  id: string;
  label: string;
}

export interface NativeLiveRigSnapshot {
  status: 'idle' | 'connecting' | 'live' | 'error';
  error: string | null;
  rig: NativeRigStatus | null;
  /** Amp/IR load problems; the rig keeps running without them. */
  loadError: string | null;
  trimDb: number;
  inputGateDb: number;
  inputChannel: number;
  outputPair: number;
  /** Selected driver id (`"asio:<DriverName>"` or `"wasapi"`), or `null` to auto-detect on start. */
  driver: string | null;
  /** Optional WASAPI/OS input & output device overrides (falls back to Settings → Audio Interface). */
  inputDevice: string | null;
  outputDevice: string | null;
  /** Requested buffer size; the interface may run another (see `rig.bufferFrames`). */
  bufferFrames: number;
  /** Loudest raw input peak over the last few seconds (0–1 of full scale), for the level hint. */
  heldPeak: number;
  /** Live but waiting for the user to confirm headphones on a non-interface input. */
  awaitingHeadphones: boolean;
}

const LIVE_VOLUME = 0.85;
const POLL_MS = 125;
const STORAGE_TRIM_DB = 'gt_live_rig_trim_db';
const STORAGE_INPUT_GATE_DB = 'gt_live_rig_input_gate_db';
const STORAGE_CHANNEL = 'gt_live_rig_input_channel';
const STORAGE_OUTPUT_PAIR = 'gt_live_rig_output_pair';
const STORAGE_BUFFER = 'gt_live_rig_buffer_frames';
const STORAGE_DRIVER = 'gt_live_rig_driver';
const STORAGE_INPUT_DEVICE = 'gt_live_rig_input_device';
const STORAGE_OUTPUT_DEVICE = 'gt_live_rig_output_device';
/** Polls the level hint looks back over (~4 s at POLL_MS). */
const PEAK_HOLD_POLLS = 32;

/** Ultra-low-latency (8–16 for ASIO interfaces) up to safe 256-sample buffers. */
export const LIVE_BUFFER_OPTIONS = [8, 16, 32, 64, 128, 256] as const;
export const DEFAULT_LIVE_BUFFER = 64;

export function normalizeBufferFrames(value: number): number {
  return (LIVE_BUFFER_OPTIONS as readonly number[]).includes(value) ? value : DEFAULT_LIVE_BUFFER;
}

export function buildRigParams(
  board: PedalboardConfig,
  trimDb: number,
  inputGateDb: number = DEFAULT_INPUT_GATE_DB,
): NativeRigParams {
  const { nam } = board;
  return {
    trimDb: clampTrimDb(trimDb),
    inputGateDb: clampInputGateDb(inputGateDb),
    namEnabled: nam.enabled,
    inputDb: nam.inputDb,
    outputDb: nam.outputDb,
    normalize: nam.normalize,
    gateThresholdDb: nam.gateThresholdDb,
    eqEnabled: nam.eqEnabled,
    bass: nam.bass,
    mid: nam.mid,
    treble: nam.treble,
    cabEnabled: nam.cabEnabled,
    volume: LIVE_VOLUME,
  };
}

/** Enabled pedals in signal-chain order, as the native rig takes them. */
export function buildPedalSpecs(board: PedalboardConfig): NativePedalSpec[] {
  return board.pedals
    .filter((p) => p.enabled)
    .map((p) => ({ type: p.type, position: p.position, params: { ...p.params } }));
}

/** Maps a linear peak to a 0–1 meter over -60…0 dBFS. */
export function peakToMeter(peak: number): number {
  if (!(peak > 0)) return 0;
  const db = 20 * Math.log10(peak);
  return Math.min(1, Math.max(0, (db + 60) / 60));
}

function readNumber(key: string, fallback: number): number {
  try {
    const raw = window.localStorage.getItem(key);
    const n = raw === null ? NaN : Number(raw);
    return Number.isFinite(n) ? n : fallback;
  } catch {
    return fallback;
  }
}

function writeNumber(key: string, value: number): void {
  try {
    window.localStorage.setItem(key, String(value));
  } catch {
    // Non-critical.
  }
}

function readOptionalString(key: string): string | null {
  try {
    const raw = window.localStorage.getItem(key);
    if (!raw) return null;
    const trimmed = raw.trim();
    return trimmed.length > 0 && trimmed !== 'auto' ? trimmed : null;
  } catch {
    return null;
  }
}

function writeString(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Non-critical.
  }
}

async function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke: tauriInvoke } = await import('@tauri-apps/api/core');
  return tauriInvoke<T>(cmd, args);
}

/** Lists available live-rig drivers (ASIO drivers + WASAPI on Windows; native driver elsewhere). */
export async function listLiveRigDrivers(): Promise<LiveRigDriverOption[]> {
  return invoke<LiveRigDriverOption[]>('live_rig_list_drivers');
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

/** Decodes an IR at the engine's rate (the browser resamples it) and returns channel 0. */
async function decodeIrAt(bytes: ArrayBuffer, sampleRate: number): Promise<number[]> {
  const ctx = new OfflineAudioContext(1, 1, sampleRate);
  const buf = await ctx.decodeAudioData(bytes.slice(0));
  return Array.from(buf.getChannelData(0));
}

/**
 * Desktop live rig controller: starts the native engine, keeps it in step with the pedalboard,
 * and polls its status for the meter. Audio never passes through the webview.
 */
export class NativeLiveRig {
  private snapshot: NativeLiveRigSnapshot = {
    status: 'idle',
    error: null,
    rig: null,
    loadError: null,
    trimDb: clampTrimDb(readNumber(STORAGE_TRIM_DB, 0)),
    inputGateDb: clampInputGateDb(readNumber(STORAGE_INPUT_GATE_DB, DEFAULT_INPUT_GATE_DB)),
    inputChannel: Math.max(0, Math.round(readNumber(STORAGE_CHANNEL, 0))),
    outputPair: Math.max(0, Math.round(readNumber(STORAGE_OUTPUT_PAIR, 0))),
    driver: readOptionalString(STORAGE_DRIVER),
    inputDevice: readOptionalString(STORAGE_INPUT_DEVICE),
    outputDevice: readOptionalString(STORAGE_OUTPUT_DEVICE),
    bufferFrames: normalizeBufferFrames(readNumber(STORAGE_BUFFER, DEFAULT_LIVE_BUFFER)),
    heldPeak: 0,
    awaitingHeadphones: false,
  };
  private listeners = new Set<() => void>();
  private board: PedalboardConfig | null = null;
  private loadedModelId: string | null | undefined = undefined;
  private loadedIrKey: string | null | undefined = undefined;
  private sentPedalsSig: string | undefined = undefined;
  private pollId: number | null = null;
  private micOutputAllowed = false;
  private recentPeaks: number[] = [];
  private session = 0;

  public getSnapshot = (): NativeLiveRigSnapshot => this.snapshot;

  public subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  public async start(board: PedalboardConfig): Promise<void> {
    const session = ++this.session;
    this.board = board;
    this.loadedModelId = undefined;
    this.loadedIrKey = undefined;
    this.sentPedalsSig = undefined;
    this.recentPeaks = [];
    this.update({ status: 'connecting', error: null, loadError: null, awaitingHeadphones: false, heldPeak: 0 });
    try {
      const prefs = loadNativeAudioPrefs();
      await invoke('live_rig_set_params', {
        params: buildRigParams(board, this.snapshot.trimDb, this.snapshot.inputGateDb),
      });
      const rig = await this.openStreams(
        this.snapshot.inputDevice ?? prefs.inputDevice,
        this.snapshot.outputDevice ?? prefs.outputDevice,
      );
      if (session !== this.session) return;
      const safe = rig.inputIsInterface || this.micOutputAllowed;
      if (safe) await invoke('live_rig_set_output_open', { open: true });
      const activeDriver = rig.driverId || this.snapshot.driver;
      this.update({ status: 'live', rig, driver: activeDriver, awaitingHeadphones: !safe });
      this.startPolling(session);
      await this.syncBoard(board);
    } catch (err) {
      if (session !== this.session) return;
      this.update({ status: 'error', error: errorText(err), rig: null });
    }
  }

  public async stop(): Promise<void> {
    this.session++;
    this.stopPolling();
    this.update({ status: 'idle', rig: null, awaitingHeadphones: false, loadError: null });
    try {
      await invoke('live_rig_stop');
    } catch (err) {
      this.update({ status: 'error', error: errorText(err) });
    }
  }

  /**
   * Changes the driver (e.g. a specific ASIO driver or WASAPI). While live this reopens only
   * the streams and replays the rig state.
   */
  public async setDriver(driver: string): Promise<void> {
    const next = driver.trim() || null;
    if (next) writeString(STORAGE_DRIVER, next);
    this.update({ driver: next });
    if (this.snapshot.status !== 'live') return;
    await this.reopenStreamsLive();
  }

  /**
   * Changes the WASAPI/OS input device. While live this reopens only the streams.
   */
  public async setInputDevice(device: string | null): Promise<void> {
    const next = device?.trim() || null;
    if (next) writeString(STORAGE_INPUT_DEVICE, next);
    this.update({ inputDevice: next });
    if (this.snapshot.status !== 'live') return;
    await this.reopenStreamsLive();
  }

  /**
   * Changes the WASAPI/OS output device. While live this reopens only the streams.
   */
  public async setOutputDevice(device: string | null): Promise<void> {
    const next = device?.trim() || null;
    if (next) writeString(STORAGE_OUTPUT_DEVICE, next);
    this.update({ outputDevice: next });
    if (this.snapshot.status !== 'live') return;
    await this.reopenStreamsLive();
  }

  /**
   * Changes the buffer size. While live this reopens only the streams: the engine keeps the rig
   * (settings, model, IR, pedals) and the output reopens without asking again.
   */
  public async setBufferFrames(frames: number): Promise<void> {
    const bufferFrames = normalizeBufferFrames(frames);
    writeNumber(STORAGE_BUFFER, bufferFrames);
    this.update({ bufferFrames });
    if (this.snapshot.status !== 'live') return;
    await this.reopenStreamsLive();
  }

  private async reopenStreamsLive(): Promise<void> {
    const session = this.session;
    const wasOpen = !this.snapshot.awaitingHeadphones;
    try {
      const prefs = loadNativeAudioPrefs();
      const rig = await this.openStreams(
        this.snapshot.inputDevice ?? prefs.inputDevice,
        this.snapshot.outputDevice ?? prefs.outputDevice,
      );
      if (session !== this.session) return;
      if (wasOpen) await invoke('live_rig_set_output_open', { open: true });
      this.update({ rig, driver: rig.driverId || this.snapshot.driver, error: null });
    } catch (err) {
      if (session !== this.session) return;
      this.stopPolling();
      this.update({ status: 'error', error: errorText(err), rig: null });
    }
  }

  private openStreams(inputDevice: string | null, outputDevice: string | null): Promise<NativeRigStatus> {
    return invoke<NativeRigStatus>('live_rig_start', {
      config: {
        inputDevice,
        outputDevice,
        bufferFrames: this.snapshot.bufferFrames,
        inputChannel: this.snapshot.inputChannel,
        outputPair: this.snapshot.outputPair,
        driver: this.snapshot.driver,
      },
    });
  }

  public confirmHeadphones(): void {
    this.micOutputAllowed = true;
    this.update({ awaitingHeadphones: false });
    void invoke('live_rig_set_output_open', { open: true });
  }

  public setTrimDb(db: number): void {
    const trimDb = clampTrimDb(db);
    writeNumber(STORAGE_TRIM_DB, trimDb);
    this.update({ trimDb });
    if (this.board && this.snapshot.status === 'live') {
      void invoke('live_rig_set_params', {
        params: buildRigParams(this.board, trimDb, this.snapshot.inputGateDb),
      });
    }
  }

  public setInputGateDb(db: number): void {
    const inputGateDb = clampInputGateDb(db);
    writeNumber(STORAGE_INPUT_GATE_DB, inputGateDb);
    this.update({ inputGateDb });
    if (this.board && this.snapshot.status === 'live') {
      void invoke('live_rig_set_params', {
        params: buildRigParams(this.board, this.snapshot.trimDb, inputGateDb),
      });
    }
  }

  public setInputChannel(channel: number): void {
    const inputChannel = Math.max(0, Math.round(channel));
    writeNumber(STORAGE_CHANNEL, inputChannel);
    this.update({ inputChannel });
    if (this.snapshot.status === 'live') void invoke('live_rig_set_input_channel', { channel: inputChannel });
  }

  public setOutputPair(pair: number): void {
    const outputPair = Math.max(0, Math.round(pair));
    writeNumber(STORAGE_OUTPUT_PAIR, outputPair);
    this.update({ outputPair });
    if (this.snapshot.status === 'live') void invoke('live_rig_set_output_pair', { pair: outputPair });
  }

  /** Sends what changed: amp parameters always; pedals, model and IR only when they change. */
  public async syncBoard(board: PedalboardConfig): Promise<void> {
    this.board = board;
    if (this.snapshot.status !== 'live' || !this.snapshot.rig) return;
    const session = this.session;
    const sampleRate = this.snapshot.rig.sampleRate;
    try {
      await invoke('live_rig_set_params', {
        params: buildRigParams(board, this.snapshot.trimDb, this.snapshot.inputGateDb),
      });
      const pedals = buildPedalSpecs(board);
      const pedalsSig = JSON.stringify(pedals);
      if (pedalsSig !== this.sentPedalsSig) {
        this.sentPedalsSig = pedalsSig;
        await invoke('live_rig_set_pedals', { pedals });
      }
      const modelId = board.nam.enabled ? board.nam.activeProfileId : null;
      if (modelId !== this.loadedModelId) {
        this.loadedModelId = modelId;
        const loaded = modelId ? await loadNamModelJson(modelId) : null;
        if (modelId && !loaded) throw new Error('The selected amp capture could not be found.');
        if (session !== this.session) return;
        await invoke('live_rig_load_model', { modelJson: loaded?.json ?? null });
      }
      const irId = board.nam.cabEnabled ? board.nam.activeIrId : null;
      const irKey = irId ? `${irId}@${sampleRate}` : null;
      if (irKey !== this.loadedIrKey) {
        this.loadedIrKey = irKey;
        const bytes = irId ? await loadCabinetIrBytes(irId) : null;
        if (irId && !bytes) throw new Error('The selected cabinet IR could not be found.');
        const samples = bytes ? await decodeIrAt(bytes, sampleRate) : null;
        if (session !== this.session) return;
        await invoke('live_rig_set_ir', { samples, sampleRate });
      }
      if (this.snapshot.loadError) this.update({ loadError: null });
    } catch (err) {
      if (session === this.session) this.update({ loadError: errorText(err) });
    }
  }

  private startPolling(session: number): void {
    this.stopPolling();
    this.pollId = window.setInterval(() => {
      void invoke<NativeRigStatus>('live_rig_status')
        .then((rig) => {
          if (session !== this.session || !rig.running) return;
          this.recentPeaks.push(rig.inputPeak);
          if (this.recentPeaks.length > PEAK_HOLD_POLLS) this.recentPeaks.shift();
          this.update({ rig, heldPeak: Math.max(...this.recentPeaks) });
        })
        .catch(() => {
          // A missed poll only delays the meter.
        });
    }, POLL_MS);
  }

  private stopPolling(): void {
    if (this.pollId !== null) {
      window.clearInterval(this.pollId);
      this.pollId = null;
    }
  }

  private update(patch: Partial<NativeLiveRigSnapshot>): void {
    this.snapshot = { ...this.snapshot, ...patch };
    this.listeners.forEach((l) => l());
  }
}
