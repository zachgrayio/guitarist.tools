import { findBundledCabinetIr, findBundledNamProfile, type Tone3000AssetRef } from './namBuiltins';
import type { InstrumentFamily } from './modes/types';

export type { Tone3000AssetRef };

export type GuitarPickupId =
  | 'humbucker-bridge'
  | 'humbucker-neck'
  | 'single-coil'
  | 'p-bass'
  | 'j-bass'
  | 'bass-active-hb';

export interface NamConfig {
  enabled: boolean;
  activeProfileId: string | null;
  activeProfileName: string | null;
  inputDb: number;
  outputDb: number;
  normalize: boolean;
  gateThresholdDb: number;
  eqEnabled: boolean;
  bass: number;
  mid: number;
  treble: number;
  cabEnabled: boolean;
  activeIrId: string | null;
  activeIrName: string | null;
  /** Runs two independent L/R round-robin takes through dual-mono NAM instances for wide studio guitars. */
  doubleTrack?: boolean;
  /** TONE3000 provenance metadata for the active `.nam` capture (encoded into saved preset JSON). */
  modelTone3000?: Tone3000AssetRef | null;
  /** TONE3000 provenance metadata for the active cabinet `.wav` IR (encoded into saved preset JSON). */
  irTone3000?: Tone3000AssetRef | null;
}

export type PedalTypeId =
  | 'comp'
  | 'ts808'
  | 'klon'
  | 'blues-driver'
  | 'ds1'
  | 'rat'
  | 'fuzz'
  | 'metal-dist'
  | 'eq7'
  | 'phaser'
  | 'chorus'
  | 'tremolo'
  | 'delay'
  | 'reverb';

export type PedalCategory = 'dynamics' | 'drive' | 'modulation';
export type PedalSlotPosition = 'pre' | 'post';

export interface PedalKnobDef {
  key: string;
  label: string;
  min: number;
  max: number;
  step: number;
  defaultValue: number;
  unit?: string;
}

export interface PedalCatalogItem {
  type: PedalTypeId;
  name: string;
  shortName: string;
  category: PedalCategory;
  defaultPosition: PedalSlotPosition;
  accentHue: string;
  description: string;
  knobs: readonly PedalKnobDef[];
}

export interface PedalInstance {
  id: string;
  type: PedalTypeId;
  enabled: boolean;
  position: PedalSlotPosition;
  params: Record<string, number>;
}

/** Complete instrument rig signal chain powered by Neural Amp Modeler (NAM) + Cabinet IR + Stompbox Pedals. */
export interface PedalboardConfig {
  pickup: GuitarPickupId;
  nam: NamConfig;
  pedals: PedalInstance[];
  /** Optional DSP voicing (`'bass'` lowers cab & drive pre-HPFs; omitted or `'guitar'` uses guitar voicing). */
  voicing?: InstrumentFamily;
}

export interface RigPreset {
  id: string;
  name: string;
  tagline: string;
  voicing?: InstrumentFamily;
  build: () => PedalboardConfig;
}

/** A user-editable or factory-seeded rig preset saved persistently in PracticeData. */
export interface SavedRigPreset {
  id: string;
  name: string;
  tagline: string;
  isFactory?: boolean;
  voicing?: InstrumentFamily;
  board: PedalboardConfig;
  updatedAt: string;
  /** When backed by `%LOCALAPPDATA%/guitarist-tools/presets/*.json` on desktop, stores its file path. */
  externalPresetPath?: string | null;
}

export const PEDAL_CATALOG: readonly PedalCatalogItem[] = [
  {
    type: 'comp',
    name: 'Dyna Comp',
    shortName: 'Comp',
    category: 'dynamics',
    defaultPosition: 'pre',
    accentHue: '#dc2626',
    description: 'Smooth sustain & even pick dynamics for cleans and leads',
    knobs: [
      { key: 'sustain', label: 'Sustain', min: 0, max: 100, step: 5, defaultValue: 50 },
      { key: 'level', label: 'Level', min: 0, max: 100, step: 5, defaultValue: 65 },
    ],
  },
  {
    type: 'ts808',
    name: 'Tube Screamer TS808',
    shortName: 'TS808',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#16a34a',
    description: 'Classic mid-hump overdrive — tightens high-gain NAM amps or warms blues',
    knobs: [
      { key: 'drive', label: 'Drive', min: 0, max: 100, step: 5, defaultValue: 25 },
      { key: 'tone', label: 'Tone', min: 0, max: 100, step: 5, defaultValue: 62 },
      { key: 'level', label: 'Level', min: 0, max: 100, step: 5, defaultValue: 78 },
    ],
  },
  {
    type: 'klon',
    name: 'Centaur Overdrive',
    shortName: 'Centaur',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#d97706',
    description: 'Transparent harmonic boost with crisp pick articulation',
    knobs: [
      { key: 'gain', label: 'Gain', min: 0, max: 100, step: 5, defaultValue: 35 },
      { key: 'treble', label: 'Treble', min: 0, max: 100, step: 5, defaultValue: 58 },
      { key: 'output', label: 'Output', min: 0, max: 100, step: 5, defaultValue: 70 },
    ],
  },
  {
    type: 'blues-driver',
    name: 'BD-2 Blues Driver',
    shortName: 'Blues Driver',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#1d4ed8',
    description: 'Dynamic, touch-sensitive blues breakup with warm harmonic bloom',
    knobs: [
      { key: 'gain', label: 'Gain', min: 0, max: 100, step: 5, defaultValue: 48 },
      { key: 'tone', label: 'Tone', min: 0, max: 100, step: 5, defaultValue: 55 },
      { key: 'level', label: 'Level', min: 0, max: 100, step: 5, defaultValue: 68 },
    ],
  },
  {
    type: 'ds1',
    name: 'DS-1 Distortion',
    shortName: 'DS-1',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#ea580c',
    description: 'Hard-clipping rock distortion with snappy upper harmonics',
    knobs: [
      { key: 'dist', label: 'Dist', min: 0, max: 100, step: 5, defaultValue: 65 },
      { key: 'tone', label: 'Tone', min: 0, max: 100, step: 5, defaultValue: 50 },
      { key: 'level', label: 'Level', min: 0, max: 100, step: 5, defaultValue: 68 },
    ],
  },
  {
    type: 'rat',
    name: 'ProCo Rat',
    shortName: 'Rat',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#52525b',
    description: 'Gritty, cutting rock & metal distortion with vintage filter sweep',
    knobs: [
      { key: 'distortion', label: 'Dist', min: 0, max: 100, step: 5, defaultValue: 70 },
      { key: 'filter', label: 'Filter', min: 0, max: 100, step: 5, defaultValue: 45 },
      { key: 'volume', label: 'Vol', min: 0, max: 100, step: 5, defaultValue: 68 },
    ],
  },
  {
    type: 'fuzz',
    name: 'Big Muff Pi Fuzz',
    shortName: 'Big Muff',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#71717a',
    description: 'Violin-like infinite sustain fuzz with classic mid-scoop tone stack',
    knobs: [
      { key: 'sustain', label: 'Sustain', min: 0, max: 100, step: 5, defaultValue: 75 },
      { key: 'tone', label: 'Tone', min: 0, max: 100, step: 5, defaultValue: 50 },
      { key: 'volume', label: 'Volume', min: 0, max: 100, step: 5, defaultValue: 65 },
    ],
  },
  {
    type: 'metal-dist',
    name: 'Heavy Metal Stomp',
    shortName: 'Metal Dist',
    category: 'drive',
    defaultPosition: 'pre',
    accentHue: '#9333ea',
    description: 'High-gain stompbox with adjustable scooped-mid chug',
    knobs: [
      { key: 'gain', label: 'Gain', min: 0, max: 100, step: 5, defaultValue: 80 },
      { key: 'scoop', label: 'Scoop', min: 0, max: 100, step: 5, defaultValue: 65 },
      { key: 'level', label: 'Level', min: 0, max: 100, step: 5, defaultValue: 65 },
    ],
  },
  {
    type: 'eq7',
    name: 'GE-7 Graphic EQ',
    shortName: '7-Band EQ',
    category: 'dynamics',
    defaultPosition: 'pre',
    accentHue: '#64748b',
    description: 'Sculpt Bass, Mid, and Treble before or after NAM',
    knobs: [
      { key: 'bass', label: 'Bass', min: 0, max: 100, step: 5, defaultValue: 55 },
      { key: 'mid', label: 'Mid', min: 0, max: 100, step: 5, defaultValue: 45 },
      { key: 'treble', label: 'Treble', min: 0, max: 100, step: 5, defaultValue: 60 },
    ],
  },
  {
    type: 'phaser',
    name: 'Phase 90 Phaser',
    shortName: 'Phase 90',
    category: 'modulation',
    defaultPosition: 'pre',
    accentHue: '#ea580c',
    description: 'Iconic 4-stage analog swirl — classic rock & EVH lead sweep',
    knobs: [
      { key: 'speed', label: 'Speed', min: 5, max: 100, step: 5, defaultValue: 35 },
      { key: 'depth', label: 'Depth', min: 10, max: 100, step: 5, defaultValue: 70 },
    ],
  },
  {
    type: 'chorus',
    name: 'CE-2 Chorus',
    shortName: 'Chorus',
    category: 'modulation',
    defaultPosition: 'post',
    accentHue: '#0284c7',
    description: 'Warm analog shimmer for clean intros and 80s arpeggios',
    knobs: [
      { key: 'rate', label: 'Rate', min: 0, max: 100, step: 5, defaultValue: 35 },
      { key: 'depth', label: 'Depth', min: 0, max: 100, step: 5, defaultValue: 55 },
      { key: 'mix', label: 'Mix', min: 0, max: 100, step: 5, defaultValue: 45 },
    ],
  },
  {
    type: 'tremolo',
    name: 'TR-2 Optical Tremolo',
    shortName: 'Tremolo',
    category: 'modulation',
    defaultPosition: 'post',
    accentHue: '#0f766e',
    description: 'Vintage tube-amp optical pulse for atmospheric chords and blues',
    knobs: [
      { key: 'rate', label: 'Rate', min: 5, max: 100, step: 5, defaultValue: 45 },
      { key: 'depth', label: 'Depth', min: 0, max: 100, step: 5, defaultValue: 55 },
    ],
  },
  {
    type: 'delay',
    name: 'Carbon Analog Delay',
    shortName: 'Delay',
    category: 'modulation',
    defaultPosition: 'post',
    accentHue: '#0d9488',
    description: 'Warm BBD-style echo repeats for solos and atmospheric riffs',
    knobs: [
      { key: 'time', label: 'Time', min: 80, max: 700, step: 20, defaultValue: 320, unit: 'ms' },
      { key: 'feedback', label: 'Fdbk', min: 0, max: 85, step: 5, defaultValue: 35 },
      { key: 'mix', label: 'Mix', min: 0, max: 100, step: 5, defaultValue: 26 },
    ],
  },
  {
    type: 'reverb',
    name: 'Spring / Hall Reverb',
    shortName: 'Reverb',
    category: 'modulation',
    defaultPosition: 'post',
    accentHue: '#2563eb',
    description: 'Natural room & amp spring ambience so guitar sits in a real space',
    knobs: [
      { key: 'decay', label: 'Decay', min: 15, max: 100, step: 5, defaultValue: 45 },
      { key: 'tone', label: 'Tone', min: 0, max: 100, step: 5, defaultValue: 60 },
      { key: 'mix', label: 'Mix', min: 0, max: 100, step: 5, defaultValue: 24 },
    ],
  },
];

export function getPedalCatalogItem(type: PedalTypeId): PedalCatalogItem {
  return PEDAL_CATALOG.find((p) => p.type === type) ?? PEDAL_CATALOG[0]!;
}

export function createDefaultNamConfig(overrides?: Partial<NamConfig>): NamConfig {
  const defaultProfile = findBundledNamProfile('nam-5153');
  const defaultIr = findBundledCabinetIr('ir-mesa');
  return {
    enabled: true,
    activeProfileId: defaultProfile?.id ?? 'nam-5153',
    activeProfileName: defaultProfile?.name ?? 'EVH 5150 III High-Gain (NAM)',
    inputDb: 0,
    outputDb: 0,
    normalize: true,
    gateThresholdDb: -68,
    eqEnabled: false,
    bass: 50,
    mid: 50,
    treble: 50,
    cabEnabled: true,
    activeIrId: defaultIr?.id ?? 'ir-mesa',
    activeIrName: defaultIr?.name ?? 'Mesa 4×12 Rectifier Cab (IR)',
    doubleTrack: true,
    ...overrides,
  };
}

export function createPedalInstance(
  type: PedalTypeId,
  overrides?: Partial<Pick<PedalInstance, 'id' | 'enabled' | 'position' | 'params'>>,
): PedalInstance {
  const spec = getPedalCatalogItem(type);
  const params: Record<string, number> = {};
  for (const knob of spec.knobs) {
    params[knob.key] = knob.defaultValue;
  }
  return {
    id: overrides?.id ?? `ped-${type}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`,
    type,
    enabled: overrides?.enabled ?? true,
    position: overrides?.position ?? spec.defaultPosition,
    params: { ...params, ...(overrides?.params ?? {}) },
  };
}

function makeNamConfigForBundled(
  profileId: string,
  irId: string,
  extra?: Partial<NamConfig>,
): NamConfig {
  const profile = findBundledNamProfile(profileId);
  const ir = findBundledCabinetIr(irId);
  return createDefaultNamConfig({
    activeProfileId: profile?.id ?? profileId,
    activeProfileName: profile?.name ?? profileId,
    activeIrId: ir?.id ?? irId,
    activeIrName: ir?.name ?? irId,
    cabEnabled: true,
    ...extra,
  });
}

/** Every Quick Rig preset runs exclusively through real trained Neural Amp Modeler captures + real `.wav` Cab IRs. */
export const RIG_PRESETS: readonly RigPreset[] = [
  {
    id: 'clean-deluxe',
    name: 'Pure Clean (Deluxe NAM)',
    tagline: 'Dyna Comp → Fender Deluxe Reverb NAM + Eminence Cab IR → Reverb',
    voicing: 'guitar',
    build: () => ({
      pickup: 'single-coil',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-deluxe', 'ir-eminence', {
        inputDb: -2,
        gateThresholdDb: -80,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('comp', { id: 'preset-comp', params: { sustain: 38, level: 65 } }),
        createPedalInstance('reverb', { id: 'preset-rev', params: { decay: 45, tone: 62, mix: 26 } }),
      ],
    }),
  },
  {
    id: 'clean-jc120',
    name: 'Clean Intro (JC-120 NAM)',
    tagline: 'Roland JC-120 NAM + Eminence Cab IR → CE-2 Chorus → Reverb',
    voicing: 'guitar',
    build: () => ({
      pickup: 'humbucker-neck',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-jc120', 'ir-eminence', {
        inputDb: 0,
        gateThresholdDb: -80,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('chorus', { id: 'preset-ch', params: { rate: 30, depth: 55, mix: 42 } }),
        createPedalInstance('reverb', { id: 'preset-rev', params: { decay: 55, tone: 64, mix: 30 } }),
      ],
    }),
  },
  {
    id: 'blues-dumble',
    name: 'Blues Lead (Dumble NAM)',
    tagline: 'Centaur OD → Dumble Overdrive NAM + Celestion Cab IR → Reverb',
    voicing: 'guitar',
    build: () => ({
      pickup: 'single-coil',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-dumble', 'ir-celestion', {
        inputDb: 0,
        gateThresholdDb: -76,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('klon', { id: 'preset-klon', params: { gain: 28, treble: 60, output: 68 } }),
        createPedalInstance('reverb', { id: 'preset-rev', params: { decay: 40, tone: 62, mix: 18 } }),
      ],
    }),
  },
  {
    id: 'british-ac10',
    name: 'British Crunch (AC10 NAM)',
    tagline: 'Centaur OD → Vox AC10 NAM + Celestion Cab IR → Reverb',
    voicing: 'guitar',
    build: () => ({
      pickup: 'single-coil',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-ac10', 'ir-celestion', {
        inputDb: 1,
        gateThresholdDb: -76,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('klon', { id: 'preset-klon', params: { gain: 34, treble: 62, output: 70 } }),
        createPedalInstance('reverb', { id: 'preset-rev', params: { decay: 36, tone: 62, mix: 16 } }),
      ],
    }),
  },
  {
    id: 'marshall-jcm800',
    name: '80s Heavy (JCM800 NAM)',
    tagline: 'TS808 → Marshall JCM800 NAM + Celestion Cab IR → Analog Delay',
    voicing: 'guitar',
    build: () => ({
      pickup: 'humbucker-bridge',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-jcm800', 'ir-celestion', {
        inputDb: 1,
        gateThresholdDb: -64,
      }),
      pedals: [
        createPedalInstance('ts808', { id: 'preset-ts', params: { drive: 18, tone: 68, level: 72 } }),
        createPedalInstance('delay', { id: 'preset-dly', params: { time: 300, feedback: 22, mix: 12 } }),
      ],
    }),
  },
  {
    id: 'metal-5153',
    name: 'Modern Metal (5150 III + Mesa)',
    tagline: 'TS808 → EVH 5150 III NAM + Mesa 4×12 Cab IR (Tight Dry Chug)',
    voicing: 'guitar',
    build: () => ({
      pickup: 'humbucker-bridge',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-5153', 'ir-mesa', {
        inputDb: 0,
        gateThresholdDb: -60,
      }),
      pedals: [
        createPedalInstance('ts808', { id: 'preset-ts', params: { drive: 10, tone: 72, level: 70 } }),
        createPedalInstance('reverb', { id: 'preset-rev', enabled: false, params: { decay: 22, tone: 60, mix: 10 } }),
      ],
    }),
  },
  {
    id: 'blues-tremolo-deluxe',
    name: 'Texas Blues (BD-2 + Deluxe NAM)',
    tagline: 'Blues Driver → Fender Deluxe Reverb NAM + Eminence Cab IR → Tremolo → Reverb',
    voicing: 'guitar',
    build: () => ({
      pickup: 'single-coil',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-deluxe', 'ir-eminence', {
        inputDb: 1,
        gateThresholdDb: -78,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('blues-driver', { id: 'preset-bd2', params: { gain: 46, tone: 58, level: 70 } }),
        createPedalInstance('tremolo', { id: 'preset-tr2', params: { rate: 42, depth: 48 } }),
        createPedalInstance('reverb', { id: 'preset-rev', params: { decay: 46, tone: 60, mix: 24 } }),
      ],
    }),
  },
  {
    id: 'classic-fuzz-jcm800',
    name: '70s Fuzz & Phase (Big Muff + JCM800)',
    tagline: 'Phase 90 → Big Muff Pi → Marshall JCM800 NAM + Celestion Cab IR → Analog Delay',
    voicing: 'guitar',
    build: () => ({
      pickup: 'humbucker-bridge',
      voicing: 'guitar',
      nam: makeNamConfigForBundled('nam-jcm800', 'ir-celestion', {
        inputDb: -1,
        gateThresholdDb: -68,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('phaser', { id: 'preset-ph90', params: { speed: 28, depth: 65 } }),
        createPedalInstance('fuzz', { id: 'preset-muff', params: { sustain: 72, tone: 52, volume: 64 } }),
        createPedalInstance('delay', { id: 'preset-dly', params: { time: 340, feedback: 28, mix: 18 } }),
      ],
    }),
  },
  {
    id: 'bass-p-clean',
    name: 'Classic P-Bass Clean (JC-120 NAM)',
    tagline: 'Dyna Comp → 7-Band EQ → JC-120 NAM (Bass Voicing, 25 Hz Cab HPF)',
    voicing: 'bass',
    build: () => ({
      pickup: 'p-bass',
      voicing: 'bass',
      nam: makeNamConfigForBundled('nam-jc120', 'ir-eminence', {
        inputDb: 1,
        outputDb: 1,
        gateThresholdDb: -80,
        eqEnabled: true,
        bass: 68,
        mid: 56,
        treble: 46,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('comp', { id: 'preset-bcomp', params: { sustain: 46, level: 68 } }),
        createPedalInstance('eq7', { id: 'preset-beq', params: { bass: 66, mid: 55, treble: 48 } }),
      ],
    }),
  },
  {
    id: 'bass-modern-active',
    name: 'Modern Active Bass Punch (Deluxe NAM)',
    tagline: 'Dyna Comp → 7-Band EQ → Deluxe NAM (Bass Voicing) → Chorus (bypassed)',
    voicing: 'bass',
    build: () => ({
      pickup: 'bass-active-hb',
      voicing: 'bass',
      nam: makeNamConfigForBundled('nam-deluxe', 'ir-eminence', {
        inputDb: 0,
        outputDb: 1,
        gateThresholdDb: -76,
        eqEnabled: true,
        bass: 64,
        mid: 42,
        treble: 64,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('comp', { id: 'preset-bcomp2', params: { sustain: 55, level: 70 } }),
        createPedalInstance('eq7', { id: 'preset-beq2', params: { bass: 64, mid: 42, treble: 64 } }),
        createPedalInstance('chorus', {
          id: 'preset-bcho',
          enabled: false,
          params: { rate: 28, depth: 40, mix: 30 },
        }),
      ],
    }),
  },
  {
    id: 'bass-rock-drive',
    name: 'Overdriven Rock Bass (Dumble NAM)',
    tagline: 'Dyna Comp → Blues Driver (24 Hz Bass HPF) → Dumble NAM + Mesa Cab (Bass Voicing)',
    voicing: 'bass',
    build: () => ({
      pickup: 'j-bass',
      voicing: 'bass',
      nam: makeNamConfigForBundled('nam-dumble', 'ir-mesa', {
        inputDb: 1,
        outputDb: 0,
        gateThresholdDb: -70,
        eqEnabled: true,
        bass: 72,
        mid: 58,
        treble: 56,
        doubleTrack: false,
      }),
      pedals: [
        createPedalInstance('comp', { id: 'preset-bcomp3', params: { sustain: 42, level: 68 } }),
        createPedalInstance('blues-driver', {
          id: 'preset-bbd',
          params: { gain: 38, tone: 54, level: 70 },
        }),
        createPedalInstance('eq7', { id: 'preset-beq3', params: { bass: 68, mid: 56, treble: 54 } }),
      ],
    }),
  },
];

export function getRigVoicing(target: SavedRigPreset | PedalboardConfig): InstrumentFamily {
  if ('board' in target) {
    return target.voicing ?? target.board.voicing ?? 'guitar';
  }
  return target.voicing ?? 'guitar';
}

export function createDefaultPedalboard(): PedalboardConfig {
  return RIG_PRESETS[5]!.build();
}

export function createDefaultPedalboardForInstrument(instrument: InstrumentFamily): PedalboardConfig {
  if (instrument === 'bass') {
    const bassPreset = RIG_PRESETS.find((p) => p.voicing === 'bass');
    if (bassPreset) return bassPreset.build();
  }
  return createDefaultPedalboard();
}

/** Deep-clones a PedalboardConfig so editing an active rig never mutates saved snapshots. */
export function clonePedalboardConfig(board: PedalboardConfig): PedalboardConfig {
  return {
    pickup: board.pickup,
    ...(board.voicing ? { voicing: board.voicing } : {}),
    nam: {
      ...board.nam,
      ...(board.nam.modelTone3000 !== undefined
        ? {
            modelTone3000: board.nam.modelTone3000 ? { ...board.nam.modelTone3000 } : null,
          }
        : {}),
      ...(board.nam.irTone3000 !== undefined
        ? {
            irTone3000: board.nam.irTone3000 ? { ...board.nam.irTone3000 } : null,
          }
        : {}),
    },
    pedals: board.pedals.map((p) => ({
      ...p,
      params: { ...p.params },
    })),
  };
}

/** Seeds the initial saved rigs collection from the curated factory NAM + Pedalboard presets. */
export function createDefaultSavedRigs(): SavedRigPreset[] {
  const now = new Date().toISOString();
  return RIG_PRESETS.map((preset) => {
    const board = preset.build();
    const voicing: InstrumentFamily = preset.voicing ?? board.voicing ?? 'guitar';
    return {
      id: preset.id,
      name: preset.name,
      tagline: preset.tagline,
      isFactory: true,
      voicing,
      board: { ...board, voicing },
      updatedAt: now,
    };
  });
}

export function addPedalToBoard(
  board: PedalboardConfig,
  type: PedalTypeId,
  position?: PedalSlotPosition,
): PedalboardConfig {
  return {
    ...board,
    pedals: [...board.pedals, createPedalInstance(type, position ? { position } : undefined)],
  };
}

export function removePedalFromBoard(board: PedalboardConfig, pedalId: string): PedalboardConfig {
  return {
    ...board,
    pedals: board.pedals.filter((p) => p.id !== pedalId),
  };
}

export function togglePedalBypass(board: PedalboardConfig, pedalId: string): PedalboardConfig {
  return {
    ...board,
    pedals: board.pedals.map((p) => (p.id === pedalId ? { ...p, enabled: !p.enabled } : p)),
  };
}

export function updatePedalParam(
  board: PedalboardConfig,
  pedalId: string,
  key: string,
  value: number,
): PedalboardConfig {
  return {
    ...board,
    pedals: board.pedals.map((p) => (p.id === pedalId ? { ...p, params: { ...p.params, [key]: value } } : p)),
  };
}

export function togglePedalPosition(board: PedalboardConfig, pedalId: string): PedalboardConfig {
  return {
    ...board,
    pedals: board.pedals.map((p) =>
      p.id === pedalId ? { ...p, position: p.position === 'pre' ? 'post' : 'pre' } : p,
    ),
  };
}

/** Moves a pedal left (-1) or right (+1) within its signal-chain slot (pre-amp or post-amp). */
export function movePedalInSlot(
  board: PedalboardConfig,
  pedalId: string,
  direction: -1 | 1,
): PedalboardConfig {
  const target = board.pedals.find((p) => p.id === pedalId);
  if (!target) return board;

  const sameSlotIndices: number[] = [];
  board.pedals.forEach((p, idx) => {
    if (p.position === target.position) sameSlotIndices.push(idx);
  });

  const posInSlot = sameSlotIndices.findIndex((idx) => board.pedals[idx]?.id === pedalId);
  const swapPos = posInSlot + direction;
  if (posInSlot < 0 || swapPos < 0 || swapPos >= sameSlotIndices.length) return board;

  const nextPedals = [...board.pedals];
  const idxA = sameSlotIndices[posInSlot]!;
  const idxB = sameSlotIndices[swapPos]!;
  const temp = nextPedals[idxA]!;
  nextPedals[idxA] = nextPedals[idxB]!;
  nextPedals[idxB] = temp;

  return { ...board, pedals: nextPedals };
}

/**
 * Moves `pedalId` to `targetPosition` ('pre' or 'post') at `targetSlotIndex` within that rail.
 * Handles both same-rail reordering and cross-rail moves cleanly without mutating `board`.
 */
export function movePedalToSlotIndex(
  board: PedalboardConfig,
  pedalId: string,
  targetPosition: PedalSlotPosition,
  targetSlotIndex: number,
): PedalboardConfig {
  const moving = board.pedals.find((p) => p.id === pedalId);
  if (!moving) return board;

  const pre: PedalInstance[] = [];
  const post: PedalInstance[] = [];

  for (const p of board.pedals) {
    if (p.id === pedalId) continue;
    if (p.position === 'pre') pre.push(p);
    else post.push(p);
  }

  const updatedPedal: PedalInstance =
    moving.position === targetPosition ? moving : { ...moving, position: targetPosition };

  const targetList = targetPosition === 'pre' ? pre : post;
  const clampedIdx = Math.max(0, Math.min(targetList.length, targetSlotIndex));
  targetList.splice(clampedIdx, 0, updatedPedal);

  return {
    ...board,
    pedals: [...pre, ...post],
  };
}

/** Selects a bundled or custom NAM profile, auto-pairing a matching cabinet IR for bundled heads. */
export function selectNamProfile(
  board: PedalboardConfig,
  profileId: string,
  profileName: string,
  suggestedIrId?: string,
  modelTone3000?: Tone3000AssetRef | null,
): PedalboardConfig {
  const ir = suggestedIrId ? findBundledCabinetIr(suggestedIrId) : undefined;
  return {
    ...board,
    nam: {
      ...board.nam,
      enabled: true,
      activeProfileId: profileId,
      activeProfileName: profileName,
      modelTone3000: modelTone3000 ?? null,
      ...(ir
        ? {
            cabEnabled: true,
            activeIrId: ir.id,
            activeIrName: ir.name,
            irTone3000: null,
          }
        : {}),
    },
  };
}

/** Formats a compact readable signal-chain summary like "TS808 → 5150 III NAM + Mesa 4×12 → Reverb". */
export function formatChainSummary(board: PedalboardConfig): string {
  const pre = board.pedals
    .filter((p) => p.enabled && p.position === 'pre')
    .map((p) => getPedalCatalogItem(p.type).shortName);
  const post = board.pedals
    .filter((p) => p.enabled && p.position === 'post')
    .map((p) => getPedalCatalogItem(p.type).shortName);

  let ampLabel: string;
  if (!board.nam.enabled) {
    ampLabel = 'Direct DI';
  } else {
    const bundled = board.nam.activeProfileId ? findBundledNamProfile(board.nam.activeProfileId) : undefined;
    const baseName = bundled?.shortName ?? board.nam.activeProfileName ?? 'NAM';
    const bundledIr = board.nam.activeIrId ? findBundledCabinetIr(board.nam.activeIrId) : undefined;
    const irTag =
      board.nam.cabEnabled && board.nam.activeIrId
        ? ` + ${bundledIr?.shortName ?? board.nam.activeIrName ?? 'Cab IR'}`
        : '';
    ampLabel = `${baseName}${irTag}`;
  }

  return [...pre, ampLabel, ...post].join(' → ');
}
