import { describe, expect, it } from 'vitest';
import { createDefaultPedalboard } from '../domain/pedalboard';
import {
  parseRigPresetJson,
  pedalboardToRigPresetFile,
  rigPresetFileToSavedRig,
} from './rigPresetsBridge';

describe('rigPresetsBridge', () => {
  it('round-trips a PedalboardConfig with TONE3000 IDs through RigPresetFile JSON', () => {
    const board = createDefaultPedalboard();
    board.nam.modelTone3000 = {
      tone_id: 4201,
      model_id: 9912,
      tone_title: 'EVH 5150 III',
      model_name: 'Red Channel',
      creator: 'toneguy',
      format: 'nam',
      download_url: 'https://www.tone3000.com/dl/9912.nam',
    };
    board.nam.irTone3000 = {
      tone_id: 5100,
      model_id: 7777,
      tone_title: 'Mesa 4x12',
      model_name: 'V30 SM57',
      creator: 'cabguy',
      format: 'ir',
      download_url: null,
    };

    const file = pedalboardToRigPresetFile('My Petrucci Lead', board);
    const json = JSON.stringify(file, null, 2);
    const parsed = parseRigPresetJson(json);
    const restored = rigPresetFileToSavedRig(parsed, {
      path: 'C:/Users/zach/AppData/Local/guitarist-tools/presets/my-petrucci-lead.json',
    });

    expect(restored.isFactory).toBe(false);
    expect(restored.name).toBe('My Petrucci Lead');
    expect(restored.externalPresetPath).toContain('my-petrucci-lead.json');
    expect(restored.board.nam.modelTone3000?.tone_id).toBe(4201);
    expect(restored.board.nam.modelTone3000?.model_id).toBe(9912);
    expect(restored.board.nam.irTone3000?.tone_id).toBe(5100);
    expect(restored.board.nam.irTone3000?.model_id).toBe(7777);
    expect(restored.board.pedals.length).toBe(board.pedals.length);
  });

  it('imports a preset created by standalone rig without web-only model_id fields', () => {
    const standaloneJson = JSON.stringify({
      name: 'Standalone 5153',
      params: {
        trimDb: 0,
        inputGateDb: -56,
        namEnabled: true,
        inputDb: 2,
        outputDb: -1,
        normalize: true,
        gateThresholdDb: -70,
        eqEnabled: true,
        bass: 60,
        mid: 45,
        treble: 68,
        cabEnabled: true,
        volume: 0.85,
        voicing: 'guitar',
      },
      pedals: [
        { id: 10, kind: 'ts808', enabled: true, position: 'pre', params: { drive: 20, tone: 65, level: 80 } },
        { id: 11, kind: 'delay', enabled: true, position: 'post', params: { time: 350, feedback: 40, mix: 30 } },
      ],
      plugins: [],
      model_path: 'D:/code/repos/guitarist.tools/public/nam/models/5153.nam',
      ir_path: 'D:/code/repos/guitarist.tools/public/nam/irs/mesa-4x12.wav',
    });

    const parsed = parseRigPresetJson(standaloneJson);
    const imported = rigPresetFileToSavedRig(parsed);
    expect(imported.isFactory).toBe(false);
    expect(imported.board.nam.activeProfileId).toBe('nam-5153');
    expect(imported.board.nam.activeIrId).toBe('ir-mesa');
    expect(imported.board.pedals.map((p) => p.type)).toEqual(['ts808', 'delay']);
  });
});
