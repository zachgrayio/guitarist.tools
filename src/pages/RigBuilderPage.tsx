import { useEffect, useMemo, useRef, useState } from 'react';
import {
  clonePedalboardConfig,
  formatChainSummary,
  getRigVoicing,
  type SavedRigPreset,
} from '../domain/pedalboard';
import { TabPlaybackEngine } from '../audio/guitarSynth';
import {
  deleteDesktopUserPreset,
  overwriteDesktopUserPreset,
  parseRigPresetJson,
  pedalboardToRigPresetFile,
  rigPresetFileToSavedRig,
  saveNewDesktopUserPreset,
} from '../audio/rigPresetsBridge';
import { useI18n } from '../i18n/useI18n';
import { usePractice } from '../state/store';
import { useWorkspaceMode } from '../state/useWorkspaceMode';
import { RigBoardView } from '../components/rig/RigBoardView';
import { LiveInputPanel } from '../components/rig/LiveInputPanel';
import { Badge, Button, Card, ModalDialog } from '../components/ui/Primitives';
import { showAppToast } from '../components/ui/AppToast';
import styles from '../components/rig/RigBuilder.module.css';

export default function RigBuilderPage() {
  const { t } = useI18n();
  const { data, setPedalboard, selectRigPreset, saveRigPreset, deleteRigPreset } = usePractice();
  const mode = useWorkspaceMode();
  const engineRef = useRef<TabPlaybackEngine | null>(null);
  const [namStatus, setNamStatus] = useState<{
    state: 'idle' | 'loading' | 'ready' | 'error';
    message?: string;
  }>({ state: 'idle' });

  const activeInstrument = mode.state.instrument;
  const boardVoicing = getRigVoicing(data.pedalboard);
  const isBassBoard = boardVoicing === 'bass';

  const { guitarRigs, bassRigs } = useMemo(() => {
    const guitar: SavedRigPreset[] = [];
    const bass: SavedRigPreset[] = [];
    for (const rig of data.savedRigs) {
      if (getRigVoicing(rig) === 'bass') bass.push(rig);
      else guitar.push(rig);
    }
    return { guitarRigs: guitar, bassRigs: bass };
  }, [data.savedRigs]);

  const visibleRigs = useMemo(() => {
    const primary = activeInstrument === 'bass' ? bassRigs : guitarRigs;
    const active = data.savedRigs.find((r) => r.id === data.activeRigId);
    if (active && !primary.some((r) => r.id === active.id)) {
      return [active, ...primary];
    }
    return primary.length > 0 ? primary : data.savedRigs;
  }, [activeInstrument, bassRigs, data.activeRigId, data.savedRigs, guitarRigs]);

  const activeSavedRig = visibleRigs.find((r) => r.id === data.activeRigId) ?? visibleRigs[0] ?? null;
  const activeSavedRigId = activeSavedRig?.id ?? null;
  const activeRigVoicing = activeSavedRig ? getRigVoicing(activeSavedRig) : activeInstrument;
  const isFactoryActive = Boolean(activeSavedRig?.isFactory);
  const canOverwriteActiveRig = Boolean(activeSavedRig && !isFactoryActive);
  const canDeleteActiveRig = Boolean(activeSavedRig && !isFactoryActive);
  const visibleUserRigs = useMemo(() => visibleRigs.filter((r) => !r.isFactory), [visibleRigs]);
  const visibleFactoryRigs = useMemo(() => visibleRigs.filter((r) => r.isFactory), [visibleRigs]);
  const importInputRef = useRef<HTMLInputElement | null>(null);
  const [trackedRigId, setTrackedRigId] = useState<string | null>(activeSavedRigId);
  const [rigNameDraft, setRigNameDraft] = useState(activeSavedRig?.name ?? 'My Custom Rig');
  const [confirmDeleteOpen, setConfirmDeleteOpen] = useState(false);

  if (trackedRigId !== activeSavedRigId) {
    setTrackedRigId(activeSavedRigId);
    setRigNameDraft(activeSavedRig?.name ?? 'My Custom Rig');
  }

  useEffect(() => {
    const engine = new TabPlaybackEngine();
    engine.onNamStatus = setNamStatus;
    engineRef.current = engine;
    return () => {
      engine.dispose();
      engineRef.current = null;
    };
  }, []);

  useEffect(() => {
    engineRef.current?.configure({
      bars: [],
      baseBpm: 120,
      speedRatio: 1.0,
      pedalboard: data.pedalboard,
      volume: 0.85,
      loopEnabled: false,
      loopRange: null,
    });
  }, [data.pedalboard]);

  const handleSelectRig = (rigId: string) => {
    selectRigPreset(rigId);
    const chosen = data.savedRigs.find((r) => r.id === rigId);
    if (chosen) setRigNameDraft(chosen.name);
  };

  const handleSaveCurrent = async () => {
    if (!activeSavedRig || activeSavedRig.isFactory) {
      showAppToast({
        tone: 'info',
        message: 'Factory presets are read-only — use Save As New to create your own preset.',
      });
      return;
    }
    const trimmed = rigNameDraft.trim() || 'Untitled Rig';
    const voicing = getRigVoicing(data.pedalboard);
    const boardClone = { ...clonePedalboardConfig(data.pedalboard), voicing };
    let externalPresetPath = activeSavedRig.externalPresetPath ?? null;
    try {
      if (externalPresetPath) {
        await overwriteDesktopUserPreset(externalPresetPath, trimmed, boardClone);
      } else {
        const entry = await saveNewDesktopUserPreset(trimmed, boardClone);
        if (entry) externalPresetPath = entry.path;
      }
    } catch (err) {
      showAppToast({
        tone: 'danger',
        message: err instanceof Error ? err.message : String(err),
      });
      return;
    }
    const next: SavedRigPreset = {
      id: activeSavedRig.id,
      name: trimmed,
      tagline: formatChainSummary(boardClone),
      isFactory: false,
      voicing,
      board: boardClone,
      updatedAt: new Date().toISOString(),
      ...(externalPresetPath ? { externalPresetPath } : {}),
    };
    saveRigPreset(next);
    showAppToast({
      tone: 'success',
      message: `Saved "${trimmed}" — synced with User Presets.`,
    });
  };

  const handleSaveAsNew = async () => {
    const baseName = rigNameDraft.trim() || 'Custom Rig';
    const existingNames = new Set(data.savedRigs.map((r) => r.name.trim().toLowerCase()));
    let uniqueName = baseName;
    if (existingNames.has(uniqueName.toLowerCase())) {
      const copyBase = baseName.replace(/\s+(Custom|Copy)(\s+\d+)?$/i, '');
      uniqueName = `${copyBase} Custom`;
      let suffix = 2;
      while (existingNames.has(uniqueName.toLowerCase())) {
        uniqueName = `${copyBase} Custom ${suffix}`;
        suffix += 1;
      }
    }
    const voicing = getRigVoicing(data.pedalboard);
    const boardClone = { ...clonePedalboardConfig(data.pedalboard), voicing };
    let externalPresetPath: string | null = null;
    try {
      const entry = await saveNewDesktopUserPreset(uniqueName, boardClone);
      if (entry) externalPresetPath = entry.path;
    } catch (err) {
      showAppToast({
        tone: 'danger',
        message: err instanceof Error ? err.message : String(err),
      });
      return;
    }
    const next: SavedRigPreset = {
      id: `rig-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
      name: uniqueName,
      tagline: formatChainSummary(boardClone),
      isFactory: false,
      voicing,
      board: boardClone,
      updatedAt: new Date().toISOString(),
      ...(externalPresetPath ? { externalPresetPath } : {}),
    };
    saveRigPreset(next);
    setRigNameDraft(uniqueName);
    showAppToast({ tone: 'success', message: `Created new user preset "${uniqueName}".` });
  };

  const handleExportJson = () => {
    const exportName = rigNameDraft.trim() || activeSavedRig?.name || 'Custom Rig';
    const presetFile = pedalboardToRigPresetFile(exportName, data.pedalboard);
    const json = JSON.stringify(presetFile, null, 2);
    const slug = exportName
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '') || 'guitarist-rig';
    const blob = new Blob([json], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${slug}.json`;
    a.click();
    URL.revokeObjectURL(url);
    showAppToast({ tone: 'success', message: `Exported "${exportName}.json" (with TONE3000 IDs).` });
  };

  const handleImportJson = async (file: File | null) => {
    if (!file) return;
    try {
      const text = await file.text();
      const parsed = parseRigPresetJson(text);
      const imported = rigPresetFileToSavedRig(parsed);
      const diskEntry = await saveNewDesktopUserPreset(imported.name, imported.board);
      const finalPreset: SavedRigPreset = diskEntry
        ? { ...imported, externalPresetPath: diskEntry.path }
        : imported;
      saveRigPreset(finalPreset);
      setRigNameDraft(finalPreset.name);
      showAppToast({ tone: 'success', message: `Imported preset "${finalPreset.name}".` });
    } catch (err) {
      showAppToast({
        tone: 'danger',
        message: err instanceof Error ? err.message : String(err),
      });
    }
  };

  const handleConfirmDelete = async () => {
    if (!activeSavedRig || !canDeleteActiveRig) return;
    const deletedName = activeSavedRig.name;
    const diskPath = activeSavedRig.externalPresetPath;
    if (diskPath) {
      try {
        await deleteDesktopUserPreset(diskPath);
      } catch (err) {
        showAppToast({
          tone: 'danger',
          message: err instanceof Error ? err.message : String(err),
        });
        return;
      }
    }
    const sameVoicingRemaining = data.savedRigs.filter(
      (r) => r.id !== activeSavedRig.id && getRigVoicing(r) === activeRigVoicing,
    );
    deleteRigPreset(activeSavedRig.id);
    if (sameVoicingRemaining[0]) {
      selectRigPreset(sameVoicingRemaining[0].id);
      setRigNameDraft(sameVoicingRemaining[0].name);
    }
    setConfirmDeleteOpen(false);
    showAppToast({ tone: 'info', message: `Deleted user preset "${deletedName}".` });
  };

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <div>
          <span className={styles.kicker}>{t('rig.kicker')}</span>
          <h1 className={styles.title}>{t('rig.title')}</h1>
          <p className={styles.subtitle}>{t('rig.subtitle')}</p>
        </div>

        <div className={styles.headerActions}>
          <Badge
            className={styles.namStatusBadge}
            title={namStatus.message}
            tone={
              namStatus.state === 'ready'
                ? 'success'
                : namStatus.state === 'error'
                  ? 'danger'
                  : namStatus.state === 'loading'
                    ? 'accent'
                    : 'neutral'
            }
          >
            {namStatus.state === 'ready'
              ? t('rig.namActive')
              : namStatus.state === 'loading'
                ? t('common.loading')
                : namStatus.state === 'error'
                  ? 'NAM Error'
                  : t('rig.namReady')}
          </Badge>
          {isBassBoard ? (
            <Button
              variant="primary"
              size="sm"
              icon="graphic_eq"
              onClick={() => engineRef.current?.auditionBassGroove()}
            >
              {t('rig.auditionBass')}
            </Button>
          ) : (
            <>
              <Button
                variant="secondary"
                size="sm"
                icon="music_note"
                onClick={() => engineRef.current?.auditionCleanChord()}
              >
                {t('rig.auditionChord')}
              </Button>
              <Button
                variant="primary"
                size="sm"
                icon="electric_bolt"
                onClick={() => engineRef.current?.auditionMetalRiff()}
              >
                {t('rig.auditionRiff')}
              </Button>
            </>
          )}
        </div>
      </header>

      <LiveInputPanel board={data.pedalboard} />

      <Card>
        <div className={styles.presetBar}>
          <div className={styles.presetFields}>
            <label className={styles.fieldCol}>
              <span>{t('rig.presets')} ({visibleRigs.length})</span>
              <select
                value={activeSavedRig?.id ?? ''}
                onChange={(e) => handleSelectRig(e.target.value)}
              >
                {visibleUserRigs.length > 0 && (
                  <optgroup label="User Presets">
                    {visibleUserRigs.map((rig) => (
                      <option key={rig.id} value={rig.id}>
                        ★ {rig.name}
                      </option>
                    ))}
                  </optgroup>
                )}
                {visibleFactoryRigs.length > 0 && (
                  <optgroup label="Factory Presets (Read-Only)">
                    {visibleFactoryRigs.map((rig) => (
                      <option key={rig.id} value={rig.id}>
                        {rig.name}
                      </option>
                    ))}
                  </optgroup>
                )}
              </select>
            </label>

            <label className={styles.fieldCol} style={{ flex: 1, minInlineSize: '12rem' }}>
              <span>{t('rig.rigName')}</span>
              <input
                type="text"
                value={rigNameDraft}
                placeholder="e.g. Thrash Rhythm 5150, Texas Blues…"
                onChange={(e) => setRigNameDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    if (canOverwriteActiveRig) {
                      void handleSaveCurrent();
                    } else {
                      void handleSaveAsNew();
                    }
                  }
                }}
              />
            </label>
          </div>

          <div className={styles.presetActions}>
            <Button
              variant="primary"
              size="sm"
              icon="save"
              disabled={!canOverwriteActiveRig}
              title={
                canOverwriteActiveRig
                  ? `Overwrite user preset "${activeSavedRig?.name}"`
                  : 'Factory presets are read-only — use Save As New'
              }
              onClick={() => void handleSaveCurrent()}
            >
              {t('rig.saveRig')}
            </Button>
            <Button
              variant="secondary"
              size="sm"
              icon="content_copy"
              onClick={() => void handleSaveAsNew()}
            >
              {t('rig.saveAsNew')}
            </Button>
            <Button
              variant="secondary"
              size="sm"
              icon="upload_file"
              title="Import a Rig Preset JSON (compatible with standalone rig)"
              onClick={() => importInputRef.current?.click()}
            >
              Import
            </Button>
            <Button
              variant="secondary"
              size="sm"
              icon="download"
              title="Export Rig Preset JSON (embeds TONE3000 IDs)"
              onClick={handleExportJson}
            >
              Export
            </Button>
            <Button
              variant="danger"
              size="sm"
              icon="delete"
              disabled={!canDeleteActiveRig}
              title={
                canDeleteActiveRig
                  ? 'Delete this user preset'
                  : 'Factory presets cannot be deleted'
              }
              onClick={() => setConfirmDeleteOpen(true)}
            >
              {t('common.delete')}
            </Button>
            <input
              ref={importInputRef}
              type="file"
              accept=".json,application/json"
              className="sr-only"
              tabIndex={-1}
              aria-label="Import Rig Preset JSON file"
              onChange={(e) => {
                void handleImportJson(e.target.files?.[0] ?? null);
                e.target.value = '';
              }}
            />
          </div>
        </div>
        {(data.pedalboard.nam.modelTone3000 || data.pedalboard.nam.irTone3000) && (
          <div style={{ display: 'flex', gap: '0.5rem', flexWrap: 'wrap', marginTop: '0.5rem' }}>
            {data.pedalboard.nam.modelTone3000 && (
              <Badge tone="accent">
                TONE3000 Amp #{data.pedalboard.nam.modelTone3000.tone_id} / Model #
                {data.pedalboard.nam.modelTone3000.model_id}
              </Badge>
            )}
            {data.pedalboard.nam.irTone3000 && (
              <Badge tone="accent">
                TONE3000 IR #{data.pedalboard.nam.irTone3000.tone_id} / Model #
                {data.pedalboard.nam.irTone3000.model_id}
              </Badge>
            )}
          </div>
        )}
      </Card>

      <RigBoardView
        board={data.pedalboard}
        namStatus={namStatus}
        onChangeBoard={setPedalboard}
      />

      <ModalDialog
        open={confirmDeleteOpen}
        title={t('rig.deleteModalTitle')}
        onClose={() => setConfirmDeleteOpen(false)}
        footer={
          <>
            <Button variant="danger" onClick={() => void handleConfirmDelete()}>
              {t('rig.deleteRig')}
            </Button>
            <Button variant="secondary" autoFocus onClick={() => setConfirmDeleteOpen(false)}>
              {t('common.cancel')}
            </Button>
          </>
        }
      >
        <p className={styles.subtitle}>
          Remove <strong>{activeSavedRig?.name}</strong> from your saved rigs?
        </p>
      </ModalDialog>
    </div>
  );
}
