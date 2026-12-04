import { useEffect, useState, useSyncExternalStore } from 'react';
import type { PedalboardConfig } from '../../domain/pedalboard';
import {
  assessInputLevel,
  classifyMonitorLatency,
  EXPECTED_INPUT_METER_POS,
  gateThresholdToMeterPos,
  INPUT_GATE_MAX_DB,
  INPUT_GATE_MIN_DB,
  isInputGateEnabled,
  MONITOR_TRIM_MAX_DB,
  MONITOR_TRIM_MIN_DB,
} from '../../audio/liveMonitorMath';
import {
  LIVE_BUFFER_OPTIONS,
  listLiveRigDrivers,
  NativeLiveRig,
  peakToMeter,
  type LiveRigDriverOption,
  type NativeLiveRigSnapshot,
} from '../../audio/nativeLiveRig';
import {
  isTauriRuntime,
  listNativeAudioDevices,
  loadNativeAudioPrefs,
  type NativeAudioDeviceList,
} from '../../audio/nativeRhythmBridge';
import { useI18n, type TranslateFn } from '../../i18n/useI18n';
import { Button, Card, ModalDialog } from '../ui/Primitives';
import styles from './LiveInputPanel.module.css';

function describeAlert(snap: NativeLiveRigSnapshot, t: TranslateFn): { text: string; danger: boolean } | null {
  if (snap.status === 'error') {
    return { text: snap.error ?? t('rig.live.startFailed'), danger: true };
  }
  if (snap.status !== 'live' || !snap.rig) return null;

  const warnings: string[] = [];
  if (snap.loadError) warnings.push(snap.loadError);
  const unsupported = snap.rig.unsupportedPedals ?? [];
  if (unsupported.length > 0) warnings.push(t('rig.live.unsupportedPedals', { pedals: unsupported.join(', ') }));

  const level = assessInputLevel(snap.heldPeak, snap.trimDb);
  if (level.status === 'clipping') {
    warnings.push(t('rig.live.levelClipping', { db: Math.abs(level.adjustDb) }));
  } else if (level.status === 'hot') {
    warnings.push(t('rig.live.levelHot', { db: Math.abs(level.adjustDb) }));
  }
  return warnings.length > 0 ? { text: warnings.join(' '), danger: level.status === 'clipping' } : null;
}

function describeLatencyTooltip(snap: NativeLiveRigSnapshot): string | undefined {
  if (snap.status !== 'live' || !snap.rig) return undefined;
  const { sampleRate, bufferFrames, hardwareLatencyMs, cushionMs, resampleMs } = snap.rig;
  const parts = [`${(sampleRate / 1000).toFixed(1)} kHz`, `${bufferFrames} smp`, `HW ${hardwareLatencyMs.toFixed(1)} ms`];
  if (cushionMs > 0.05) parts.push(`FIFO +${cushionMs.toFixed(1)} ms`);
  if (resampleMs > 0.05) parts.push(`Resample +${resampleMs.toFixed(1)} ms`);
  return parts.join(' · ');
}

function pickDefaultAsioId(asioDrivers: LiveRigDriverOption[], preferredDevice: string | null): string {
  if (asioDrivers.length === 0) return '';
  if (preferredDevice) {
    const tokens = preferredDevice
      .toUpperCase()
      .split(/[^A-Z0-9]+/)
      .filter((tok) => tok.length >= 3 && !['INPUT', 'OUTPUT', 'MONITOR', 'USB', 'AUDIO', 'DEVICE'].includes(tok));
    const match = asioDrivers.find((d) => tokens.some((tok) => d.label.toUpperCase().includes(tok)));
    if (match) return match.id;
  }
  const dedicated = asioDrivers.find(
    (d) => !d.label.toUpperCase().includes('ASIO4ALL') && !d.label.toUpperCase().includes('REALTEK'),
  );
  return dedicated?.id ?? asioDrivers[0]!.id;
}

function stripAsioSuffix(label: string): string {
  return label.replace(/\s*\(ASIO\)\s*$/i, '').trim();
}

interface AudioInventory {
  asioDrivers: LiveRigDriverOption[];
  hasWasapi: boolean;
  osDevices: NativeAudioDeviceList | null;
  defaultAsioId: string;
}

function useAudioInventory(): AudioInventory {
  const [asioDrivers, setAsioDrivers] = useState<LiveRigDriverOption[]>([]);
  const [hasWasapi, setHasWasapi] = useState(false);
  const [osDevices, setOsDevices] = useState<NativeAudioDeviceList | null>(null);

  useEffect(() => {
    let cancelled = false;
    void Promise.all([
      listLiveRigDrivers().catch(() => [] as LiveRigDriverOption[]),
      listNativeAudioDevices().catch(() => null),
    ]).then(([drivers, devices]) => {
      if (cancelled) return;
      setAsioDrivers(drivers.filter((d) => d.id.startsWith('asio:')));
      setHasWasapi(drivers.some((d) => d.id === 'wasapi'));
      setOsDevices(devices);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const preferredInput = loadNativeAudioPrefs().inputDevice ?? osDevices?.recommendedInput ?? null;
  return {
    asioDrivers,
    hasWasapi,
    osDevices,
    defaultAsioId: pickDefaultAsioId(asioDrivers, preferredInput),
  };
}

/** Desktop live play-through: guitar → native NAM amp + cab → interface outputs. */
export function LiveInputPanel({ board }: { board: PedalboardConfig }) {
  const { t } = useI18n();
  if (!isTauriRuntime()) {
    return (
      <Card>
        <p className={styles.alert}>{t('rig.live.desktopOnly')}</p>
      </Card>
    );
  }
  return <NativeLiveInputPanel board={board} />;
}

function NativeLiveInputPanel({ board }: { board: PedalboardConfig }) {
  const { t } = useI18n();
  const [rig] = useState(() => new NativeLiveRig());
  const [audioOpen, setAudioOpen] = useState(false);
  const snap = useSyncExternalStore(rig.subscribe, rig.getSnapshot);
  const { asioDrivers, hasWasapi, osDevices, defaultAsioId } = useAudioInventory();

  useEffect(() => () => void rig.stop(), [rig]);
  useEffect(() => {
    void rig.syncBoard(board);
  }, [board, rig]);

  const isOn = snap.status === 'live' || snap.status === 'connecting';
  const toggle = () => void (isOn ? rig.stop() : rig.start(board));
  const meter = peakToMeter(snap.rig?.inputPeak ?? 0);
  const clipping = (snap.rig?.inputPeak ?? 0) >= 0.98;
  const gateEnabled = isInputGateEnabled(snap.inputGateDb);
  const gateClamping = snap.status === 'live' && gateEnabled && Boolean(snap.rig?.inputGateClamping);
  const gateMeterPos = gateThresholdToMeterPos(snap.inputGateDb);
  const alert = describeAlert(snap, t);
  const latencyTier = snap.status === 'live' && snap.rig ? classifyMonitorLatency(snap.rig.latencyMs) : null;
  const latencyTooltip = describeLatencyTooltip(snap);
  const sampleRate = snap.rig?.sampleRate ?? 48_000;

  // Driver type on Windows: ASIO vs WASAPI.
  const canPickDriverType = asioDrivers.length > 0 && hasWasapi;
  const driverType: 'asio' | 'wasapi' =
    snap.driver === 'wasapi' || asioDrivers.length === 0 ? 'wasapi' : 'asio';
  const selectedAsioId =
    snap.driver && asioDrivers.some((d) => d.id === snap.driver) ? snap.driver : defaultAsioId;

  const prefs = loadNativeAudioPrefs();
  const selectedInDevice =
    snap.inputDevice ?? snap.rig?.inputDevice ?? prefs.inputDevice ?? osDevices?.recommendedInput ?? osDevices?.inputs[0]?.name ?? '';
  const selectedOutDevice =
    snap.outputDevice ?? snap.rig?.outputDevice ?? prefs.outputDevice ?? osDevices?.recommendedOutput ?? osDevices?.outputs[0]?.name ?? '';

  const osInObj = osDevices?.inputs.find((d) => d.name === selectedInDevice);
  const osOutObj = osDevices?.outputs.find((d) => d.name === selectedOutDevice);

  const inChannelCount = Math.max(1, snap.rig?.inputChannels ?? osInObj?.channels ?? 2);
  const inNames = snap.rig?.inputChannelNames ?? [];
  const outChannelCount = Math.max(1, snap.rig?.outputChannels ?? osOutObj?.channels ?? 2);
  const outNames = snap.rig?.outputChannelNames ?? [];
  const outPairCount = Math.max(1, Math.floor(outChannelCount / 2));

  const onDriverTypeChange = (nextType: 'asio' | 'wasapi') => {
    if (nextType === 'wasapi') {
      void rig.setDriver('wasapi');
    } else if (selectedAsioId) {
      void rig.setDriver(selectedAsioId);
    }
  };

  return (
    <Card>
      <div className={styles.panel}>
        {/* Main 1-row Play Live bar */}
        <div className={styles.row}>
          <Button
            variant={isOn ? 'primary' : 'secondary'}
            size="sm"
            icon={isOn ? 'graphic_eq' : 'cable'}
            role="switch"
            aria-checked={isOn}
            onClick={toggle}
          >
            {t('rig.live.toggle')}
          </Button>
          <span
            className={`${styles.latencyBadge} ${
              latencyTier === 'tight'
                ? styles.latencyTight
                : latencyTier === 'playable'
                  ? styles.latencyPlayable
                  : latencyTier === 'noticeable'
                    ? styles.latencyNoticeable
                    : styles.latencyIdle
            }`}
            title={latencyTooltip}
            aria-live="polite"
          >
            <span className={styles.latencyDot} aria-hidden="true" />
            {snap.status === 'live' && snap.rig ? `${snap.rig.latencyMs.toFixed(1)} ms` : '— ms'}
          </span>
          <div className={styles.meter} aria-hidden="true">
            <div
              className={`${styles.meterFill} ${clipping ? styles.meterClip : ''}`}
              style={{ transform: `scaleX(${meter})` }}
            />
            {gateMeterPos !== null && (
              <div className={styles.meterGate} style={{ insetInlineStart: `${gateMeterPos * 100}%` }} />
            )}
            <div className={styles.meterTarget} style={{ insetInlineStart: `${EXPECTED_INPUT_METER_POS * 100}%` }} />
          </div>
          <label className={styles.trim}>
            <span>{t('rig.live.trim')}</span>
            <input
              type="range"
              min={MONITOR_TRIM_MIN_DB}
              max={MONITOR_TRIM_MAX_DB}
              step={0.5}
              value={snap.trimDb}
              onChange={(e) => rig.setTrimDb(Number(e.target.value))}
            />
            <span className={styles.trimValue}>
              {t('rig.live.dbValue', { value: `${snap.trimDb > 0 ? '+' : ''}${snap.trimDb.toFixed(1)}` })}
            </span>
          </label>
          <label className={styles.gate} title={t('rig.live.gateHint')}>
            <span className={styles.gateLabel}>
              <span
                className={`${styles.gateLed} ${
                  !gateEnabled
                    ? styles.gateLedOff
                    : gateClamping
                      ? styles.gateLedClamping
                      : styles.gateLedOpen
                }`}
                aria-hidden="true"
              />
              {t('rig.live.gate')}
            </span>
            <input
              type="range"
              min={INPUT_GATE_MIN_DB}
              max={INPUT_GATE_MAX_DB}
              step={1}
              value={snap.inputGateDb}
              aria-valuetext={
                gateEnabled
                  ? t('rig.live.dbValue', { value: `${snap.inputGateDb}` })
                  : t('rig.live.gateOff')
              }
              onChange={(e) => rig.setInputGateDb(Number(e.target.value))}
            />
            <span className={styles.gateValue}>
              {gateEnabled
                ? t('rig.live.dbValue', { value: `${snap.inputGateDb}` })
                : t('rig.live.gateOff')}
            </span>
          </label>
          <Button
            variant={audioOpen ? 'primary' : 'secondary'}
            size="sm"
            icon="tune"
            aria-expanded={audioOpen}
            onClick={() => setAudioOpen((v) => !v)}
          >
            {t('rig.live.audio')}
          </Button>
        </div>

        {/* Collapsible Audio Drawer */}
        {audioOpen && (
          <div className={styles.drawer}>
            {canPickDriverType && (
              <label className={styles.field}>
                <span>{t('rig.live.driver')}</span>
                <select
                  value={driverType}
                  disabled={snap.status === 'connecting'}
                  onChange={(e) => onDriverTypeChange(e.target.value as 'asio' | 'wasapi')}
                >
                  <option value="asio">ASIO</option>
                  <option value="wasapi">WASAPI</option>
                </select>
              </label>
            )}

            {driverType === 'asio' && asioDrivers.length > 0 ? (
              <label className={styles.field}>
                <span>{t('rig.live.device')}</span>
                <select
                  value={selectedAsioId}
                  disabled={snap.status === 'connecting'}
                  onChange={(e) => void rig.setDriver(e.target.value)}
                >
                  {asioDrivers.map((d) => (
                    <option key={d.id} value={d.id}>
                      {stripAsioSuffix(d.label)}
                    </option>
                  ))}
                </select>
              </label>
            ) : (
              <>
                {osDevices && osDevices.inputs.length > 0 && (
                  <label className={styles.field}>
                    <span>{t('rig.live.inDevice')}</span>
                    <select
                      value={selectedInDevice}
                      disabled={snap.status === 'connecting'}
                      onChange={(e) => void rig.setInputDevice(e.target.value)}
                    >
                      {osDevices.inputs.map((d) => (
                        <option key={d.name} value={d.name}>
                          {d.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
                {osDevices && osDevices.outputs.length > 0 && (
                  <label className={styles.field}>
                    <span>{t('rig.live.outDevice')}</span>
                    <select
                      value={selectedOutDevice}
                      disabled={snap.status === 'connecting'}
                      onChange={(e) => void rig.setOutputDevice(e.target.value)}
                    >
                      {osDevices.outputs.map((d) => (
                        <option key={d.name} value={d.name}>
                          {d.name}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
              </>
            )}

            <label className={styles.field}>
              <span>{t('rig.live.input')}</span>
              <select value={snap.inputChannel} onChange={(e) => rig.setInputChannel(Number(e.target.value))}>
                {Array.from({ length: inChannelCount }, (_, i) => (
                  <option key={i} value={i}>
                    {inNames[i] ? `${i + 1} · ${inNames[i]}` : t('rig.live.channel', { n: i + 1 })}
                  </option>
                ))}
              </select>
            </label>

            <label className={styles.field}>
              <span>{t('rig.live.output')}</span>
              <select value={snap.outputPair} onChange={(e) => rig.setOutputPair(Number(e.target.value))}>
                {Array.from({ length: outPairCount }, (_, pair) => {
                  const l = pair * 2;
                  const r = l + 1;
                  const label =
                    outNames[l] && outNames[r]
                      ? `${l + 1}–${r + 1} · ${outNames[l]}`
                      : `${l + 1}–${r + 1}`;
                  return (
                    <option key={pair} value={pair}>
                      {label}
                    </option>
                  );
                })}
              </select>
            </label>

            <label className={styles.field}>
              <span>{t('rig.live.buffer')}</span>
              <select
                value={snap.bufferFrames}
                disabled={snap.status === 'connecting'}
                onChange={(e) => void rig.setBufferFrames(Number(e.target.value))}
              >
                {LIVE_BUFFER_OPTIONS.map((frames) => (
                  <option key={frames} value={frames}>
                    {t('rig.live.bufferOption', { frames, ms: ((frames / sampleRate) * 1000).toFixed(1) })}
                  </option>
                ))}
              </select>
            </label>
          </div>
        )}

        {/* Only render an alert line on actual errors or clipping/hot-input warnings */}
        {alert && (
          <p className={`${styles.alert} ${alert.danger ? styles.alertDanger : styles.alertWarn}`} aria-live="polite">
            {alert.text}
          </p>
        )}
      </div>

      <ModalDialog
        open={snap.awaitingHeadphones}
        title={t('rig.live.headphonesTitle')}
        onClose={() => {
          if (rig.getSnapshot().awaitingHeadphones) void rig.stop();
        }}
        footer={
          <>
            <Button variant="primary" onClick={() => rig.confirmHeadphones()}>
              {t('rig.live.headphonesConfirm')}
            </Button>
            <Button variant="secondary" autoFocus onClick={() => void rig.stop()}>
              {t('common.cancel')}
            </Button>
          </>
        }
      >
        <p className={styles.alert}>
          {t('rig.live.headphonesBody', { device: snap.rig?.inputDevice ?? t('rig.live.headphonesUnknownDevice') })}
        </p>
      </ModalDialog>
    </Card>
  );
}
