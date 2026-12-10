import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { selectNamProfile, type PedalboardConfig } from '../../domain/pedalboard';
import type { NamProfileMetadata } from '../../domain/namBuiltins';
import {
  deleteCabinetIr,
  deleteUploadedNamProfile,
  listCabinetIrs,
  listNamProfiles,
  saveUploadedCabinetIr,
  saveUploadedNamFile,
  type StoredIrMeta,
} from '../../audio/namLibraryDb';
import type { T3kFormatFilter } from '../../audio/tone3000Client';
import { Badge, Button } from '../ui/Primitives';
import { Tone3000Modal } from './Tone3000Modal';
import styles from './PedalboardModal.module.css';

interface NamAmpPanelProps {
  board: PedalboardConfig;
  engineStatus: { state: 'idle' | 'loading' | 'ready' | 'error'; message?: string };
  onChangeBoard: (next: PedalboardConfig) => void;
}

/** Exclusive Neural Amp Modeler (NAM WASM) amp head & real `.wav` Speaker Cabinet IR configurator. */
export function NamAmpPanel({ board, engineStatus, onChangeBoard }: NamAmpPanelProps) {
  const { nam } = board;
  const [profiles, setProfiles] = useState<NamProfileMetadata[]>([]);
  const [irs, setIrs] = useState<StoredIrMeta[]>([]);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [t3kModal, setT3kModal] = useState<{ open: boolean; format: T3kFormatFilter }>({
    open: false,
    format: 'nam',
  });
  const namInputRef = useRef<HTMLInputElement | null>(null);
  const irInputRef = useRef<HTMLInputElement | null>(null);

  const reloadLibrary = useCallback(async () => {
    const [nextProfiles, nextIrs] = await Promise.all([listNamProfiles(), listCabinetIrs()]);
    setProfiles(nextProfiles);
    setIrs(nextIrs);
  }, []);

  useEffect(() => {
    let active = true;
    void Promise.all([listNamProfiles(), listCabinetIrs()]).then(([nextProfiles, nextIrs]) => {
      if (!active) return;
      setProfiles(nextProfiles);
      setIrs(nextIrs);
    });
    return () => {
      active = false;
    };
  }, []);

  const savedNamIds = useMemo(() => new Set(profiles.map((p) => p.id)), [profiles]);
  const savedIrIds = useMemo(() => new Set(irs.map((ir) => ir.id)), [irs]);

  const updateNam = (patch: Partial<PedalboardConfig['nam']>) => {
    onChangeBoard({ ...board, nam: { ...nam, ...patch } });
  };

  const handleUploadNam = async (file: File | null) => {
    if (!file) return;
    setUploadError(null);
    try {
      const meta = await saveUploadedNamFile(file);
      const updated = await listNamProfiles();
      setProfiles(updated);
      const isFullRig = meta.gearType === 'amp_cab' || meta.gearType === 'amp_pedal_cab';
      updateNam({
        enabled: true,
        activeProfileId: meta.id,
        activeProfileName: meta.name,
        modelTone3000: null,
        cabEnabled: isFullRig ? false : nam.cabEnabled,
      });
    } catch (err) {
      setUploadError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteNam = async (profile: NamProfileMetadata) => {
    await deleteUploadedNamProfile(profile.id);
    const updated = await listNamProfiles();
    setProfiles(updated);
    if (nam.activeProfileId === profile.id) {
      const fallback = updated[0] ?? null;
      updateNam({
        activeProfileId: fallback?.id ?? null,
        activeProfileName: fallback?.name ?? null,
      });
    }
  };

  const handleUploadIr = async (file: File | null) => {
    if (!file) return;
    setUploadError(null);
    try {
      const saved = await saveUploadedCabinetIr(file);
      const updated = await listCabinetIrs();
      setIrs(updated);
      updateNam({
        cabEnabled: true,
        activeIrId: saved.id,
        activeIrName: saved.name,
        irTone3000: null,
      });
    } catch (err) {
      setUploadError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteIr = async (ir: StoredIrMeta) => {
    await deleteCabinetIr(ir.id);
    const updated = await listCabinetIrs();
    setIrs(updated);
    if (nam.activeIrId === ir.id) {
      const nextIr = updated[0] ?? null;
      updateNam({
        activeIrId: nextIr?.id ?? null,
        activeIrName: nextIr?.name ?? null,
      });
    }
  };

  const activeMeta = profiles.find((p) => p.id === nam.activeProfileId) ?? null;

  return (
    <div className={styles.namPanel}>
      <div className={styles.namHeaderRow}>
        <div className={styles.toolbarGroup}>
          <span className={styles.sectionLabel}>Neural Amp Modeler (NAM)</span>
          <Badge
            className={styles.namStatusBadge}
            title={engineStatus.message}
            tone={
              engineStatus.state === 'ready'
                ? 'success'
                : engineStatus.state === 'error'
                  ? 'danger'
                  : 'info'
            }
          >
            {engineStatus.state === 'ready'
              ? 'NAM Active'
              : engineStatus.state === 'loading'
                ? 'Loading…'
                : engineStatus.state === 'error'
                  ? 'NAM Error'
                  : 'NAM Ready'}
          </Badge>
          {activeMeta && <Badge tone="neutral">{activeMeta.architecture}</Badge>}
        </div>

        <div className={styles.toolbarGroup}>
          <input
            ref={namInputRef}
            type="file"
            accept=".nam,application/json"
            className="sr-only"
            tabIndex={-1}
            aria-label="Load custom NAM amp model file"
            onChange={(e) => {
              void handleUploadNam(e.target.files?.[0] ?? null);
              e.target.value = '';
            }}
          />
          <Button
            variant="secondary"
            size="sm"
            icon="cloud_download"
            onClick={() => setT3kModal({ open: true, format: 'nam' })}
          >
            TONE3000…
          </Button>
          <Button variant="primary" size="sm" icon="upload_file" onClick={() => namInputRef.current?.click()}>
            Load Custom .nam
          </Button>
        </div>
      </div>

      <p className={styles.namHint}>
        Real 48 kHz dry electric guitar DI multi-samples (round-robin + dual-mono stereo double-tracking)
        feeding Steven Atkinson&apos;s <code>NeuralAmpModelerCore</code> WASM &amp; <code>.wav</code> speaker IRs. Import more captures from{' '}
        <a href="https://www.tone3000.com/" target="_blank" rel="noreferrer" className={styles.namLink}>
          TONE3000
        </a>{' '}
        or{' '}
        <a href="https://tonehunt.org/" target="_blank" rel="noreferrer" className={styles.namLink}>
          ToneHunt
        </a>
        .
      </p>

      <div className={styles.namProfileList} role="radiogroup" aria-label="Neural Amp Modeler amp captures">
        {profiles.map((profile) => {
          const isSelected = nam.activeProfileId === profile.id;
          return (
            <div
              key={profile.id}
              className={`${styles.namProfileItem} ${isSelected ? styles.namProfileSelected : ''}`}
            >
              <button
                type="button"
                role="radio"
                aria-checked={isSelected}
                className={styles.namProfileBtn}
                onClick={() =>
                  onChangeBoard(
                    selectNamProfile(
                      board,
                      profile.id,
                      profile.name,
                      profile.defaultIrId,
                      profile.tone3000 ?? null,
                    ),
                  )
                }
              >
                <span className={styles.namProfileName}>{profile.name}</span>
                <span className={styles.namProfileMeta}>
                  {profile.architecture}
                  {profile.toneType ? ` · ${profile.toneType}` : ''}
                  {profile.character ? ` · ${profile.character}` : ''}
                </span>
              </button>
              {!profile.isBuiltIn && (
                <button
                  type="button"
                  className={styles.iconBtn}
                  onClick={() => void handleDeleteNam(profile)}
                  aria-label={`Delete ${profile.name}`}
                  title="Remove saved .nam capture"
                >
                  ×
                </button>
              )}
            </div>
          );
        })}
      </div>

      <div className={styles.toneStackGrid}>
        <label className={styles.knobRow}>
          <span className={styles.knobMeta}>
            <span>Input</span>
            <span className="mono-tabular">
              {nam.inputDb > 0 ? `+${nam.inputDb}` : nam.inputDb} dB
            </span>
          </span>
          <input
            type="range"
            min={-20}
            max={20}
            step={1}
            value={nam.inputDb}
            onChange={(e) => updateNam({ inputDb: Number(e.target.value) })}
          />
        </label>

        <label className={styles.knobRow}>
          <span className={styles.knobMeta}>
            <span>Noise Gate</span>
            <span className="mono-tabular">
              {nam.gateThresholdDb <= -79 ? 'Off' : `${nam.gateThresholdDb} dB`}
            </span>
          </span>
          <input
            type="range"
            min={-80}
            max={-20}
            step={2}
            value={nam.gateThresholdDb}
            onChange={(e) => updateNam({ gateThresholdDb: Number(e.target.value) })}
          />
        </label>

        <label className={styles.knobRow}>
          <span className={styles.knobMeta}>
            <span>Output</span>
            <span className="mono-tabular">
              {nam.outputDb > 0 ? `+${nam.outputDb}` : nam.outputDb} dB
            </span>
          </span>
          <input
            type="range"
            min={-20}
            max={20}
            step={1}
            value={nam.outputDb}
            onChange={(e) => updateNam({ outputDb: Number(e.target.value) })}
          />
        </label>
      </div>

      <div className={styles.namToggleRow}>
        <button
          type="button"
          className={`${styles.ampChip} ${nam.normalize ? styles.ampChipActive : ''}`}
          aria-pressed={nam.normalize}
          onClick={() => updateNam({ normalize: !nam.normalize })}
        >
          Normalize Loudness {nam.normalize ? 'On' : 'Off'}
        </button>

        <button
          type="button"
          className={`${styles.ampChip} ${nam.eqEnabled ? styles.ampChipActive : ''}`}
          aria-pressed={nam.eqEnabled}
          onClick={() => updateNam({ eqEnabled: !nam.eqEnabled })}
        >
          Post-NAM EQ {nam.eqEnabled ? 'On' : 'Off'}
        </button>
      </div>

      {nam.eqEnabled && (
        <div className={styles.toneStackGrid}>
          {(
            [
              ['bass', 'Bass'],
              ['mid', 'Mid'],
              ['treble', 'Treble'],
            ] as const
          ).map(([key, label]) => (
            <label key={key} className={styles.knobRow}>
              <span className={styles.knobMeta}>
                <span>{label}</span>
                <span className="mono-tabular">{nam[key]}</span>
              </span>
              <input
                type="range"
                min={0}
                max={100}
                step={2}
                value={nam[key]}
                onChange={(e) => updateNam({ [key]: Number(e.target.value) })}
              />
            </label>
          ))}
        </div>
      )}

      <div className={styles.cabSection}>
        <div className={styles.namHeaderRow}>
          <div className={styles.toolbarGroup}>
            <span className={styles.sectionLabel}>Speaker Cabinet IR (.wav)</span>
            <button
              type="button"
              className={`${styles.ampChip} ${nam.cabEnabled ? styles.ampChipActive : ''}`}
              aria-pressed={nam.cabEnabled}
              onClick={() => updateNam({ cabEnabled: !nam.cabEnabled })}
            >
              {nam.cabEnabled ? 'Cab IR On' : 'Bypass (Full-Rig .nam)'}
            </button>
          </div>
          <input
            ref={irInputRef}
            type="file"
            accept=".wav,audio/wav"
            className="sr-only"
            tabIndex={-1}
            aria-label="Load custom speaker cabinet IR WAV file"
            onChange={(e) => {
              void handleUploadIr(e.target.files?.[0] ?? null);
              e.target.value = '';
            }}
          />
          <div className={styles.toolbarGroup}>
            <Button
              variant="secondary"
              size="sm"
              icon="cloud_download"
              onClick={() => setT3kModal({ open: true, format: 'ir' })}
            >
              TONE3000…
            </Button>
            <Button variant="secondary" size="sm" icon="speaker" onClick={() => irInputRef.current?.click()}>
              Load Custom .wav IR
            </Button>
          </div>
        </div>

        {nam.cabEnabled && (
          <div className={styles.brandRow}>
            {irs.map((ir) => {
              const active = nam.activeIrId === ir.id;
              return (
                <div key={ir.id} className={styles.irChipWrap}>
                  <button
                    type="button"
                    className={`${styles.ampChip} ${active ? styles.ampChipActive : ''}`}
                    title={ir.character}
                    onClick={() =>
                      updateNam({
                        cabEnabled: true,
                        activeIrId: ir.id,
                        activeIrName: ir.name,
                        irTone3000: ir.tone3000 ?? null,
                      })
                    }
                  >
                    {ir.name}
                  </button>
                  {!ir.isBuiltIn && (
                    <button
                      type="button"
                      className={styles.iconBtn}
                      onClick={() => void handleDeleteIr(ir)}
                      aria-label={`Delete IR ${ir.name}`}
                    >
                      ×
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>

      {(uploadError || (engineStatus.state === 'error' && engineStatus.message)) && (
        <div className={styles.namError} role="alert">
          {uploadError ?? engineStatus.message}
        </div>
      )}

      <Tone3000Modal
        open={t3kModal.open}
        initialFormat={t3kModal.format}
        board={board}
        savedNamIds={savedNamIds}
        savedIrIds={savedIrIds}
        onChangeBoard={onChangeBoard}
        onLibraryChanged={reloadLibrary}
        onClose={() => setT3kModal((cur) => ({ ...cur, open: false }))}
      />
    </div>
  );
}
