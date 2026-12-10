import { NamModel } from '@opendaw/nam-wasm';
import type { InstrumentFamily } from './modes/types';

/** TONE3000 provenance metadata matching Rust `rig_session::Tone3000AssetRef` byte-for-byte. */
export interface Tone3000AssetRef {
  tone_id: number;
  model_id: number;
  tone_title: string;
  model_name: string;
  creator: string;
  format: string;
  download_url?: string | null;
}

export interface NamProfileMetadata {
  id: string;
  name: string;
  shortName: string;
  brand: 'Clean' | 'British' | 'Marshall' | 'High-Gain' | 'Custom';
  voicing?: InstrumentFamily;
  fileName: string;
  assetPath?: string;
  defaultIrId?: string;
  architecture: string;
  isArch2: boolean;
  gearType?: string;
  gearMake?: string;
  gearModel?: string;
  toneType?: string;
  modeledBy?: string;
  loudnessDb?: number;
  character?: string;
  isBuiltIn?: boolean;
  tone3000?: Tone3000AssetRef;
}

export interface BuiltInCabinetIr {
  id: string;
  name: string;
  shortName: string;
  voicing?: InstrumentFamily;
  fileName: string;
  assetPath: string;
  character: string;
  isBuiltIn: true;
}

/**
 * Bundled MIT-licensed trained Neural Amp Modeler captures (TONE3000 A2 SlimmableContainer)
 * stored under `public/nam/models/`.
 */
export const BUNDLED_NAM_PROFILES: readonly NamProfileMetadata[] = [
  {
    id: 'nam-deluxe',
    name: 'Fender Deluxe Reverb (NAM)',
    shortName: 'Deluxe NAM',
    brand: 'Clean',
    fileName: 'deluxe-a2.nam',
    assetPath: 'nam/models/deluxe-a2.nam',
    defaultIrId: 'ir-eminence',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'Fender',
    gearModel: 'Deluxe Reverb',
    toneType: 'clean',
    modeledBy: 'TONE3000',
    loudnessDb: -8.8,
    character: 'Warm American tube clean with glassy chime & dynamic breakup',
    isBuiltIn: true,
  },
  {
    id: 'nam-jc120',
    name: 'Roland JC-120 Clean (NAM)',
    shortName: 'JC-120 NAM',
    brand: 'Clean',
    fileName: 'jc.nam',
    assetPath: 'nam/models/jc.nam',
    defaultIrId: 'ir-eminence',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'Roland',
    gearModel: 'JC-120',
    toneType: 'clean',
    modeledBy: 'TONE3000',
    loudnessDb: -21.7,
    character: 'Crystal-clear solid-state headroom — iconic metal clean intros',
    isBuiltIn: true,
  },
  {
    id: 'nam-ac10',
    name: 'Vox AC10 Crunch (NAM)',
    shortName: 'AC10 NAM',
    brand: 'British',
    fileName: 'ac10.nam',
    assetPath: 'nam/models/ac10.nam',
    defaultIrId: 'ir-celestion',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'Vox',
    gearModel: 'AC10',
    toneType: 'crunch',
    modeledBy: 'TONE3000',
    loudnessDb: -19.0,
    character: 'Chimey EL84 British breakup with rich midrange sparkle',
    isBuiltIn: true,
  },
  {
    id: 'nam-dumble',
    name: 'Dumble Overdrive Special (NAM)',
    shortName: 'Dumble NAM',
    brand: 'British',
    fileName: 'dumble.nam',
    assetPath: 'nam/models/dumble.nam',
    defaultIrId: 'ir-celestion',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'Dumble',
    gearModel: 'ODS',
    toneType: 'overdrive',
    modeledBy: 'TONE3000',
    loudnessDb: -13.3,
    character: 'Thick, touch-sensitive blues & fusion lead overdrive',
    isBuiltIn: true,
  },
  {
    id: 'nam-jcm800',
    name: 'Marshall JCM800 (NAM)',
    shortName: 'JCM800 NAM',
    brand: 'Marshall',
    fileName: 'jcm.nam',
    assetPath: 'nam/models/jcm.nam',
    defaultIrId: 'ir-celestion',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'Marshall',
    gearModel: 'JCM800',
    toneType: 'crunch',
    modeledBy: 'TONE3000',
    loudnessDb: -20.3,
    character: 'Iconic 80s hard rock & heavy metal upper-mid roar',
    isBuiltIn: true,
  },
  {
    id: 'nam-5153',
    name: 'EVH 5150 III High-Gain (NAM)',
    shortName: '5150 III NAM',
    brand: 'High-Gain',
    fileName: '5153.nam',
    assetPath: 'nam/models/5153.nam',
    defaultIrId: 'ir-mesa',
    architecture: 'NAM A2',
    isArch2: true,
    gearType: 'amp',
    gearMake: 'EVH',
    gearModel: '5150 III',
    toneType: 'hi_gain',
    modeledBy: 'TONE3000',
    loudnessDb: -23.1,
    character: 'Tight, saturated modern metal & thrash high-gain head',
    isBuiltIn: true,
  },
];

/**
 * Bundled MIT-licensed `.wav` speaker cabinet Impulse Responses (TONE3000)
 * stored under `public/nam/irs/`.
 */
export const BUNDLED_CABINET_IRS: readonly BuiltInCabinetIr[] = [
  {
    id: 'ir-mesa',
    name: 'Mesa 4×12 Rectifier Cab (IR)',
    shortName: 'Mesa 4×12',
    fileName: 'mesa.wav',
    assetPath: 'nam/irs/mesa.wav',
    character: 'Tight, punchy 4×12 V30 metal cabinet',
    isBuiltIn: true,
  },
  {
    id: 'ir-celestion',
    name: 'Celestion British Cab (IR)',
    shortName: 'Celestion Cab',
    fileName: 'celestion.wav',
    assetPath: 'nam/irs/celestion.wav',
    character: 'Classic British crunch & rock speaker voice',
    isBuiltIn: true,
  },
  {
    id: 'ir-eminence',
    name: 'Eminence Open-Back Clean (IR)',
    shortName: 'Eminence Cab',
    fileName: 'eminence.wav',
    assetPath: 'nam/irs/eminence.wav',
    character: 'Open, glassy American clean guitar speaker',
    isBuiltIn: true,
  },
];

export function getBundledNamProfiles(): readonly NamProfileMetadata[] {
  return BUNDLED_NAM_PROFILES;
}

export function findBundledNamProfile(id: string): NamProfileMetadata | undefined {
  return BUNDLED_NAM_PROFILES.find((p) => p.id === id);
}

export function findBundledCabinetIr(id: string): BuiltInCabinetIr | undefined {
  return BUNDLED_CABINET_IRS.find((ir) => ir.id === id);
}

/** Parses and validates a `.nam` JSON string (A1 WaveNet, A2 WaveNet, SlimmableContainer, or LSTM). */
export function parseNamProfileMetadata(
  rawJson: string,
  fileName: string,
  id: string,
): NamProfileMetadata {
  const parsed = NamModel.parse(rawJson);
  const hasWeights = Array.isArray(parsed?.weights) || parsed?.architecture === 'SlimmableContainer' || typeof parsed?.config === 'object';
  if (!parsed || typeof parsed.architecture !== 'string' || !hasWeights) {
    throw new Error('Invalid .nam file: missing architecture or model data.');
  }

  const isArch2 =
    parsed.architecture === 'SlimmableContainer' ||
    (parsed.architecture === 'WaveNet' && NamModel.isArchitecture2(parsed));

  const meta = parsed.metadata;
  const cleanField = (val?: string) => (val && val !== 'T3K-Null' ? val.trim() : undefined);
  const gearMake = cleanField(meta?.gear_make);
  const gearModel = cleanField(meta?.gear_model);
  const toneType = cleanField(meta?.tone_type);
  const fallbackName = fileName.replace(/\.nam$/i, '');
  const composedGear = [gearMake, gearModel].filter(Boolean).join(' ').trim();
  const displayName = cleanField(meta?.name) || composedGear || fallbackName || 'Custom NAM Capture';

  return {
    id,
    name: displayName,
    shortName: displayName.length > 18 ? `${displayName.slice(0, 17)}…` : displayName,
    brand: 'Custom',
    fileName,
    architecture: isArch2 ? 'NAM A2' : parsed.architecture,
    isArch2,
    gearType: cleanField(meta?.gear_type),
    gearMake,
    gearModel,
    toneType,
    modeledBy: cleanField(meta?.modeled_by),
    loudnessDb: typeof meta?.loudness === 'number' ? meta.loudness : undefined,
    isBuiltIn: false,
  };
}
