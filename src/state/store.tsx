import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type {
  BpmLogEntry,
  MetronomeSound,
  PracticeData,
  RoutineLength,
  SessionRecord,
  SongProgressState,
  StageBlockOverride,
  Subdivision,
  Workout,
} from '../domain/types';
import type { UploadedTabSong } from '../domain/tabModel';
import {
  normalizeExercisePreferences,
  normalizeSubdivision,
  type ExercisePreferences,
} from '../domain/exercisePrefs';
import {
  clonePedalboardConfig,
  type PedalboardConfig,
  type SavedRigPreset,
} from '../domain/pedalboard';
import {
  upsertPracticeActivityList,
  type PracticeActivityEntry,
} from '../domain/practiceActivity';
import {
  EMPTY_SONG_PRACTICE_MAP,
  normalizeSongPracticeMap,
  type SongPracticeMap,
} from '../tracks/songMarkersMath';
import {
  clampSongPlaybackRate,
  normalizeTrackStudioPreferences,
  type TrackStudioPreferences,
} from '../domain/trackStudioPrefs';
import { normalizeGuitarTuning, type GuitarTuningConfig } from '../domain/tuning';
import {
  DEFAULT_WORKSPACE_MODE,
  normalizeWorkspaceMode,
} from '../domain/modes/specs';
import type {
  FretCountOption,
  InstrumentFamily,
  PracticeProfileId,
} from '../domain/modes/types';
import {
  applyFretCountOverride,
  applyPracticeProfile,
  scrubDeletedRigFromParked,
  scrubDeletedWorkoutFromParked,
  switchInstrumentWorkspace,
} from '../domain/modes/workspace';
import { normalizeLocale, type LocaleCode } from '../i18n/catalog';
import { MASTERY_STAGES } from '../data/stages';
import { isTauriRuntime } from '../audio/nativeRhythmBridge';
import { listDesktopUserPresets } from '../audio/rigPresetsBridge';
import { readDesktopDocument, writeDesktopDocument } from './desktopStorage';
import {
  createInitialPracticeData,
  loadPracticeData,
  MAX_LOG_HISTORY,
  normalizePracticeData,
  savePracticeData,
} from './storage';
import {
  PracticeContext,
  type ExercisePrefsSection,
  type PracticeContextValue,
  type TrackMixPresetPatch,
} from './practiceContext';

// eslint-disable-next-line react-refresh/only-export-components
export { usePractice } from './practiceContext';

function makeId(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
}

export function PracticeProvider({ children }: { children: ReactNode }) {
  const [rawData, setData] = useState<PracticeData>(() => loadPracticeData());
  const desktopHydratedRef = useRef(!isTauriRuntime());

  // Guard trackStudio & exercisePrefs across live HMR or partial snapshots
  const data = useMemo(() => {
    const needsTrackStudioNorm =
      !rawData.trackStudio ||
      !Number.isFinite(rawData.trackStudio.syncedTabZoom) ||
      !rawData.trackStudio.syncedTabOffsetByJobId ||
      !rawData.trackStudio.syncedTabKeyByJobId ||
      !rawData.trackStudio.songPracticeByJobId ||
      !rawData.trackStudio.defaultSeparationMode ||
      !rawData.trackStudio.songSpeedRamp;
    const needsExerciseNorm =
      !rawData.exercisePrefs ||
      !rawData.exercisePrefs.exercisesNav ||
      !rawData.exercisePrefs.gallop ||
      !rawData.exercisePrefs.gallop.speedRamp ||
      !rawData.exercisePrefs.callResponse ||
      !rawData.exercisePrefs.openChords ||
      !rawData.exercisePrefs.barreChords ||
      !rawData.exercisePrefs.strumming ||
      !rawData.exercisePrefs.strumming.practiceMode ||
      !rawData.exercisePrefs.bending ||
      !rawData.exercisePrefs.bending.curveShape ||
      !rawData.exercisePrefs.scaleExplorer ||
      !rawData.exercisePrefs.bassPatterns ||
      !rawData.exercisePrefs.tabPlayer ||
      !rawData.exercisePrefs.tabPlayer.speedRamp ||
      !rawData.workspaceMode ||
      !rawData.lastSubdivisionByExercise ||
      !(
        rawData.metronomeSubdivision === 1 ||
        rawData.metronomeSubdivision === 2 ||
        rawData.metronomeSubdivision === 3 ||
        rawData.metronomeSubdivision === 4
      );
    if (!needsTrackStudioNorm && !needsExerciseNorm) return rawData;
    return {
      ...rawData,
      workspaceMode: normalizeWorkspaceMode(rawData.workspaceMode, DEFAULT_WORKSPACE_MODE),
      metronomeSubdivision: normalizeSubdivision(rawData.metronomeSubdivision, 1),
      lastSubdivisionByExercise: rawData.lastSubdivisionByExercise ?? {},
      trackStudio: normalizeTrackStudioPreferences(rawData.trackStudio),
      exercisePrefs: normalizeExercisePreferences(rawData.exercisePrefs),
    };
  }, [rawData]);

  const latestDataRef = useRef(data);
  useEffect(() => {
    latestDataRef.current = data;
  }, [data]);

  // On Desktop, hydrate from portable practice.json (or migrate existing WebView storage to disk on first launch)
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let active = true;
    void readDesktopDocument('practice')
      .then((raw) => {
        if (!active) return;
        desktopHydratedRef.current = true;
        if (raw) {
          try {
            const parsed = JSON.parse(raw) as Partial<PracticeData>;
            setData(normalizePracticeData(parsed));
            return;
          } catch {
            // Fall through to re-write valid local snapshot
          }
        }
        void writeDesktopDocument('practice', JSON.stringify(loadPracticeData())).catch(() => {});
      })
      .catch(() => {
        desktopHydratedRef.current = true;
      });
    return () => {
      active = false;
    };
  }, []);

  // Merge user presets from the shared `%LOCALAPPDATA%/guitarist-tools/presets/` folder on Tauri
  // so presets created in standalone `rig` (egui / TUI) appear automatically in the desktop web app.
  useEffect(() => {
    if (!isTauriRuntime()) return;
    let active = true;
    void listDesktopUserPresets()
      .then((diskPresets) => {
        if (!active || diskPresets.length === 0) return;
        setData((prev) => {
          const normPath = (p?: string | null) =>
            p ? p.replace(/\\/g, '/').toLowerCase() : '';
          const byPath = new Map(diskPresets.map((p) => [normPath(p.externalPresetPath), p]));
          const seenPaths = new Set<string>();
          const merged: SavedRigPreset[] = [];
          for (const existing of prev.savedRigs) {
            const key = normPath(existing.externalPresetPath);
            if (key && byPath.has(key)) {
              const fresh = byPath.get(key)!;
              merged.push({ ...fresh, id: existing.id });
              seenPaths.add(key);
            } else {
              merged.push(existing);
            }
          }
          const added = diskPresets.filter((p) => !seenPaths.has(normPath(p.externalPresetPath)));
          return added.length > 0 || merged.some((m, i) => m !== prev.savedRigs[i])
            ? { ...prev, savedRigs: [...added, ...merged] }
            : prev;
        });
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      savePracticeData(data);
      if (isTauriRuntime() && desktopHydratedRef.current) {
        void writeDesktopDocument('practice', JSON.stringify(data)).catch(() => {});
      }
    }, 250);
    return () => window.clearTimeout(timer);
  }, [data]);

  // Flush the latest snapshot immediately if the window closes before the debounce fires
  useEffect(() => {
    const flushNow = () => {
      const snapshot = latestDataRef.current;
      savePracticeData(snapshot);
      if (isTauriRuntime() && desktopHydratedRef.current) {
        void writeDesktopDocument('practice', JSON.stringify(snapshot)).catch(() => {});
      }
    };
    window.addEventListener('pagehide', flushNow);
    window.addEventListener('beforeunload', flushNow);
    return () => {
      window.removeEventListener('pagehide', flushNow);
      window.removeEventListener('beforeunload', flushNow);
    };
  }, []);

  // Automatically migrate any legacy practice.json tabSongs into the unified Tabs → Songs folder
  useEffect(() => {
    if (!desktopHydratedRef.current || rawData.tabSongs.length === 0) return;
    let active = true;
    const pendingSongs = rawData.tabSongs;
    void import('./tabLibraryDb')
      .then(({ migrateLegacyTabSongsIntoLibrary }) => migrateLegacyTabSongsIntoLibrary(pendingSongs))
      .then(() => {
        if (!active) return;
        setData((prev) => (prev.tabSongs.length > 0 ? { ...prev, tabSongs: [] } : prev));
      });
    return () => {
      active = false;
    };
  }, [rawData.tabSongs]);

  const setActiveStage = useCallback((stageId: string) => {
    setData((prev) => ({ ...prev, activeStageId: stageId }));
  }, []);

  const graduateStage = useCallback((stageId: string) => {
    setData((prev) => {
      const graduated = prev.graduatedStageIds.includes(stageId)
        ? prev.graduatedStageIds
        : [...prev.graduatedStageIds, stageId];
      const currentIdx = MASTERY_STAGES.findIndex((s) => s.id === stageId);
      const nextStage = MASTERY_STAGES[currentIdx + 1];
      return {
        ...prev,
        graduatedStageIds: graduated,
        activeStageId: nextStage ? nextStage.id : prev.activeStageId,
      };
    });
  }, []);

  const setActiveSong = useCallback((songId: string, part?: 'rhythm' | 'solo') => {
    setData((prev) => ({
      ...prev,
      activeSongId: songId,
      activeSongPart: part ?? prev.activeSongPart,
    }));
  }, []);

  const setRoutineLength = useCallback((routineLength: RoutineLength) => {
    setData((prev) => ({ ...prev, routineLength }));
  }, []);

  const setMetronomeSound = useCallback((metronomeSound: MetronomeSound) => {
    setData((prev) => ({ ...prev, metronomeSound }));
  }, []);

  const setMetronomeSubdivision = useCallback((subdivision: Subdivision) => {
    const normalized = normalizeSubdivision(subdivision, 1);
    setData((prev) => {
      if (prev.metronomeSubdivision === normalized) return prev;
      return {
        ...prev,
        metronomeSubdivision: normalized,
        trackStudio: {
          ...prev.trackStudio,
          smartMetronomeSubdivision: normalized,
        },
      };
    });
  }, []);

  const rememberExerciseSubdivision = useCallback((exerciseId: string, subdivision: Subdivision) => {
    const normalized = normalizeSubdivision(subdivision, 1);
    setData((prev) => ({
      ...prev,
      metronomeSubdivision: normalized,
      lastSubdivisionByExercise: {
        ...(prev.lastSubdivisionByExercise ?? {}),
        [exerciseId]: normalized,
      },
    }));
  }, []);

  const updateExercisePrefs = useCallback(
    <K extends ExercisePrefsSection>(section: K, patch: Partial<ExercisePreferences[K]>) => {
      setData((prev) => {
        const current = normalizeExercisePreferences(prev.exercisePrefs);
        return {
          ...prev,
          exercisePrefs: normalizeExercisePreferences({
            ...current,
            [section]: {
              ...current[section],
              ...patch,
            },
          }),
        };
      });
    },
    [],
  );

  const setGuitarTuning = useCallback((guitarTuning: GuitarTuningConfig) => {
    setData((prev) => {
      const activeInstrument = prev.workspaceMode?.instrument ?? 'guitar';
      return { ...prev, guitarTuning: normalizeGuitarTuning(guitarTuning, activeInstrument) };
    });
  }, []);

  const setWorkspaceInstrument = useCallback((instrument: InstrumentFamily) => {
    setData((prev) => switchInstrumentWorkspace(prev, instrument));
  }, []);

  const setPracticeProfile = useCallback((profile: PracticeProfileId) => {
    setData((prev) => applyPracticeProfile(prev, profile));
  }, []);

  const setFretCountOverride = useCallback((override: FretCountOption | undefined) => {
    setData((prev) => applyFretCountOverride(prev, override));
  }, []);

  const setCountInEnabled = useCallback((countInEnabled: boolean) => {
    setData((prev) => {
      if (prev.trackStudio.countInEnabled === countInEnabled) return prev;
      return {
        ...prev,
        trackStudio: { ...prev.trackStudio, countInEnabled },
      };
    });
  }, []);

  const updateTrackStudioPrefs = useCallback(
    (patch: Partial<Omit<TrackStudioPreferences, 'trackMixByJobId' | 'songPracticeByJobId'>>) => {
      setData((prev) => ({
        ...prev,
        trackStudio: normalizeTrackStudioPreferences({
          ...prev.trackStudio,
          ...patch,
          songPracticeByJobId: prev.trackStudio.songPracticeByJobId,
          trackMixByJobId: prev.trackStudio.trackMixByJobId,
        }),
      }));
    },
    [],
  );

  const saveSongPracticeMap = useCallback(
    (jobId: string, updater: (prev: SongPracticeMap) => SongPracticeMap) => {
      if (!jobId) return;
      setData((prev) => {
        const current = prev.trackStudio.songPracticeByJobId[jobId] ?? EMPTY_SONG_PRACTICE_MAP;
        const nextRaw = updater(current);
        const normalized = normalizeSongPracticeMap(nextRaw);
        const nextMap = { ...prev.trackStudio.songPracticeByJobId };
        if (normalized) {
          nextMap[jobId] = normalized;
        } else {
          delete nextMap[jobId];
        }
        return {
          ...prev,
          trackStudio: {
            ...prev.trackStudio,
            songPracticeByJobId: nextMap,
          },
        };
      });
    },
    [],
  );

  const saveTrackMixPreset = useCallback((jobId: string, patch: TrackMixPresetPatch) => {
    if (!jobId) return;
    setData((prev) => {
      const existing = prev.trackStudio.trackMixByJobId[jobId] ?? {
        masterVolume: 1.0,
        stemVolumes: {},
      };
      const mergedStemVolumes = patch.stemVolumes
        ? { ...existing.stemVolumes, ...patch.stemVolumes }
        : existing.stemVolumes;
      const resolvedPlaybackRate =
        patch.playbackRate !== undefined
          ? clampSongPlaybackRate(patch.playbackRate)
          : existing.playbackRate;
      const nextPreset = {
        masterVolume:
          patch.masterVolume !== undefined
            ? Math.max(0, Math.min(1.5, patch.masterVolume))
            : existing.masterVolume,
        ...(resolvedPlaybackRate !== undefined ? { playbackRate: resolvedPlaybackRate } : {}),
        ...(patch.guitarMode ?? existing.guitarMode
          ? { guitarMode: patch.guitarMode ?? existing.guitarMode }
          : {}),
        stemVolumes: mergedStemVolumes,
      };
      return {
        ...prev,
        trackStudio: {
          ...prev.trackStudio,
          trackMixByJobId: {
            ...prev.trackStudio.trackMixByJobId,
            [jobId]: nextPreset,
          },
        },
      };
    });
  }, []);

  const clearTrackMixPresets = useCallback(() => {
    setData((prev) => ({
      ...prev,
      trackStudio: { ...prev.trackStudio, trackMixByJobId: {} },
    }));
  }, []);

  const setStageBlockOverride = useCallback((exerciseId: string, patch: StageBlockOverride) => {
    setData((prev) => ({
      ...prev,
      stageOverrides: {
        ...prev.stageOverrides,
        [exerciseId]: { ...prev.stageOverrides[exerciseId], ...patch },
      },
    }));
  }, []);

  const rememberExerciseBpm = useCallback((exerciseId: string, bpm: number) => {
    setData((prev) => {
      if (prev.lastBpmByExercise[exerciseId] === bpm) return prev;
      return {
        ...prev,
        lastBpmByExercise: { ...prev.lastBpmByExercise, [exerciseId]: bpm },
      };
    });
  }, []);

  const logBpm = useCallback((exerciseId: string, bpm: number, subdivision: Subdivision, note?: string) => {
    const activeInstrument = latestDataRef.current.workspaceMode?.instrument;
    const entry: BpmLogEntry = {
      id: makeId('bpm'),
      exerciseId,
      bpm,
      subdivision,
      dateIso: new Date().toISOString(),
      note: note?.trim() || undefined,
      ...(activeInstrument ? { instrument: activeInstrument } : {}),
    };
    setData((prev) => ({
      ...prev,
      lastBpmByExercise: { ...prev.lastBpmByExercise, [exerciseId]: bpm },
      bpmLogs: [...prev.bpmLogs, entry].slice(-MAX_LOG_HISTORY),
    }));
    return entry;
  }, []);

  const recordSession = useCallback((record: Omit<SessionRecord, 'id' | 'dateIso'>) => {
    const activeInstrument = record.instrument ?? latestDataRef.current.workspaceMode?.instrument;
    const entry: SessionRecord = {
      ...record,
      ...(activeInstrument ? { instrument: activeInstrument } : {}),
      id: makeId('sess'),
      dateIso: new Date().toISOString(),
    };
    setData((prev) => ({ ...prev, sessions: [entry, ...prev.sessions].slice(0, MAX_LOG_HISTORY) }));
  }, []);

  const upsertPracticeActivity = useCallback((entry: PracticeActivityEntry) => {
    setData((prev) => ({
      ...prev,
      practiceActivities: upsertPracticeActivityList(prev.practiceActivities, entry),
    }));
  }, []);

  const deletePracticeActivity = useCallback((entryId: string) => {
    setData((prev) => ({
      ...prev,
      practiceActivities: prev.practiceActivities.filter((entry) => entry.id !== entryId),
    }));
  }, []);

  const updateSongProgress = useCallback((songId: string, patch: Partial<SongProgressState>) => {
    setData((prev) => {
      const existing = prev.songProgress[songId] ?? { rhythmStatus: 'not-started', soloStatus: 'not-started' };
      return {
        ...prev,
        songProgress: {
          ...prev.songProgress,
          [songId]: { ...existing, ...patch },
        },
      };
    });
  }, []);

  const upsertCustomWorkout = useCallback((workout: Workout) => {
    const stamped: Workout = { ...workout, updatedAt: new Date().toISOString() };
    setData((prev) => {
      const exists = prev.customWorkouts.some((w) => w.id === stamped.id);
      const customWorkouts = exists
        ? prev.customWorkouts.map((w) => (w.id === stamped.id ? stamped : w))
        : [stamped, ...prev.customWorkouts];
      return { ...prev, customWorkouts };
    });
  }, []);

  const deleteCustomWorkout = useCallback((workoutId: string) => {
    setData((prev) => ({
      ...prev,
      customWorkouts: prev.customWorkouts.filter((w) => w.id !== workoutId),
      activeTodayWorkoutId:
        prev.activeTodayWorkoutId === workoutId ? undefined : prev.activeTodayWorkoutId,
      parkedWorkspaces: scrubDeletedWorkoutFromParked(prev.parkedWorkspaces, workoutId),
    }));
  }, []);

  const setActiveTodayWorkout = useCallback((workoutId: string | undefined) => {
    setData((prev) => ({
      ...prev,
      activeTodayWorkoutId: workoutId,
    }));
  }, []);

  const applyVoiceRoutine = useCallback((workout: Workout) => {
    const stamped: Workout = {
      ...workout,
      source: workout.source ?? 'voice',
      isPinned: true,
      updatedAt: new Date().toISOString(),
    };
    setData((prev) => {
      const exists = prev.customWorkouts.some((w) => w.id === stamped.id);
      const customWorkouts = exists
        ? prev.customWorkouts.map((w) => (w.id === stamped.id ? stamped : w))
        : [stamped, ...prev.customWorkouts];
      return {
        ...prev,
        customWorkouts,
        activeTodayWorkoutId: stamped.id,
      };
    });
  }, []);

  const upsertTabSong = useCallback((song: UploadedTabSong) => {
    const stamped: UploadedTabSong = { ...song, updatedAt: new Date().toISOString() };
    setData((prev) => {
      const exists = prev.tabSongs.some((s) => s.id === stamped.id);
      const tabSongs = exists
        ? prev.tabSongs.map((s) => (s.id === stamped.id ? stamped : s))
        : [stamped, ...prev.tabSongs];
      return { ...prev, tabSongs };
    });
  }, []);

  const deleteTabSong = useCallback((songId: string) => {
    setData((prev) => ({
      ...prev,
      tabSongs: prev.tabSongs.filter((s) => s.id !== songId),
    }));
  }, []);

  const setPedalboard = useCallback((pedalboard: PedalboardConfig) => {
    setData((prev) => ({ ...prev, pedalboard }));
  }, []);

  const selectRigPreset = useCallback((rigId: string) => {
    setData((prev) => {
      const target = prev.savedRigs.find((r) => r.id === rigId);
      if (!target) return prev;
      return {
        ...prev,
        activeRigId: target.id,
        pedalboard: clonePedalboardConfig(target.board),
      };
    });
  }, []);

  const saveRigPreset = useCallback((rig: SavedRigPreset) => {
    setData((prev) => {
      const existing = prev.savedRigs.find((r) => r.id === rig.id);
      // Never overwrite factory / checked-in presets: fork into a new user preset instead.
      const isOverwritingFactory = Boolean(existing?.isFactory || rig.isFactory);
      const stamped: SavedRigPreset = {
        ...rig,
        id: isOverwritingFactory
          ? `rig-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`
          : rig.id,
        isFactory: false,
        board: clonePedalboardConfig(rig.board),
        updatedAt: new Date().toISOString(),
      };
      const exists = !isOverwritingFactory && prev.savedRigs.some((r) => r.id === stamped.id);
      const savedRigs = exists
        ? prev.savedRigs.map((r) => (r.id === stamped.id ? stamped : r))
        : [stamped, ...prev.savedRigs];
      return {
        ...prev,
        savedRigs,
        activeRigId: stamped.id,
        pedalboard: clonePedalboardConfig(stamped.board),
      };
    });
  }, []);

  const deleteRigPreset = useCallback((rigId: string) => {
    setData((prev) => {
      const target = prev.savedRigs.find((r) => r.id === rigId);
      // Factory presets are strictly read-only and cannot be deleted.
      if (!target || target.isFactory) return prev;
      const targetVoicing = target.voicing ?? target.board.voicing ?? 'guitar';
      const remaining = prev.savedRigs.filter((r) => r.id !== rigId);
      const remainingSameVoicing = remaining.filter(
        (r) => (r.voicing ?? r.board.voicing ?? 'guitar') === targetVoicing,
      );
      if (remainingSameVoicing.length === 0) return prev;
      const nextActive =
        prev.activeRigId === rigId
          ? (remainingSameVoicing[0]?.id ?? remaining[0]?.id)
          : prev.activeRigId;
      return {
        ...prev,
        savedRigs: remaining,
        activeRigId: nextActive,
        parkedWorkspaces: scrubDeletedRigFromParked(prev.parkedWorkspaces, rigId, remaining),
      };
    });
  }, []);

  const setGeminiApiKey = useCallback((key: string) => {
    setData((prev) => ({ ...prev, geminiApiKey: key.trim() || undefined }));
  }, []);

  const setLanguage = useCallback((locale: LocaleCode) => {
    const safe = normalizeLocale(locale);
    setData((prev) => (prev.language === safe ? prev : { ...prev, language: safe }));
  }, []);

  const setCheckForUpdates = useCallback((enabled: boolean) => {
    setData((prev) => (prev.checkForUpdates === enabled ? prev : { ...prev, checkForUpdates: enabled }));
  }, []);

  const setLeftHandedMode = useCallback((enabled: boolean) => {
    setData((prev) => (prev.leftHandedMode === enabled ? prev : { ...prev, leftHandedMode: enabled }));
  }, []);

  const replaceAllData = useCallback((next: PracticeData) => {
    setData(normalizePracticeData(next));
  }, []);

  const resetStatisticsOnly = useCallback(() => {
    setData((prev) => ({
      ...prev,
      sessions: [],
      bpmLogs: [],
      practiceActivities: [],
      lastBpmByExercise: {},
    }));
  }, []);

  const resetAllData = useCallback(() => {
    setData((prev) => ({
      ...createInitialPracticeData(),
      language: prev.language,
    }));
  }, []);

  const value = useMemo<PracticeContextValue>(
    () => ({
      data,
      setActiveStage,
      graduateStage,
      setActiveSong,
      setRoutineLength,
      setMetronomeSound,
      setMetronomeSubdivision,
      rememberExerciseSubdivision,
      updateExercisePrefs,
      setGuitarTuning,
      setWorkspaceInstrument,
      setPracticeProfile,
      setFretCountOverride,
      setCountInEnabled,
      updateTrackStudioPrefs,
      saveTrackMixPreset,
      saveSongPracticeMap,
      clearTrackMixPresets,
      setStageBlockOverride,
      rememberExerciseBpm,
      logBpm,
      recordSession,
      upsertPracticeActivity,
      deletePracticeActivity,
      updateSongProgress,
      upsertCustomWorkout,
      deleteCustomWorkout,
      setActiveTodayWorkout,
      applyVoiceRoutine,
      upsertTabSong,
      deleteTabSong,
      setPedalboard,
      selectRigPreset,
      saveRigPreset,
      deleteRigPreset,
      setGeminiApiKey,
      setLanguage,
      setCheckForUpdates,
      setLeftHandedMode,
      replaceAllData,
      resetStatisticsOnly,
      resetAllData,
    }),
    [
      data,
      setActiveStage,
      graduateStage,
      setActiveSong,
      setRoutineLength,
      setMetronomeSound,
      setMetronomeSubdivision,
      rememberExerciseSubdivision,
      updateExercisePrefs,
      setGuitarTuning,
      setWorkspaceInstrument,
      setPracticeProfile,
      setFretCountOverride,
      setCountInEnabled,
      updateTrackStudioPrefs,
      saveTrackMixPreset,
      saveSongPracticeMap,
      clearTrackMixPresets,
      setStageBlockOverride,
      rememberExerciseBpm,
      logBpm,
      recordSession,
      upsertPracticeActivity,
      deletePracticeActivity,
      updateSongProgress,
      upsertCustomWorkout,
      deleteCustomWorkout,
      setActiveTodayWorkout,
      applyVoiceRoutine,
      upsertTabSong,
      deleteTabSong,
      setPedalboard,
      selectRigPreset,
      saveRigPreset,
      deleteRigPreset,
      setGeminiApiKey,
      setLanguage,
      setCheckForUpdates,
      setLeftHandedMode,
      replaceAllData,
      resetStatisticsOnly,
      resetAllData,
    ],
  );

  return <PracticeContext.Provider value={value}>{children}</PracticeContext.Provider>;
}
