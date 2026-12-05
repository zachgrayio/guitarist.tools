import { describe, expect, it } from 'vitest';
import {
  loadCabinetIrBytes,
  loadNamModelJson,
  registerAuditionCabinetIr,
  registerAuditionNamJson,
} from './namLibraryDb';
import {
  buildSearchQueryString,
  DEFAULT_T3K_PUBLISHABLE_KEY,
  formatGearBadge,
  isToneFullRig,
  isToneIr,
  normalizeModel,
  normalizeTone,
  tone3000SavedIrId,
  tone3000SavedNamId,
} from './tone3000Client';

describe('tone3000Client', () => {
  it('ships only a public publishable key, never a secret key', () => {
    expect(DEFAULT_T3K_PUBLISHABLE_KEY.startsWith('t3k_pub_')).toBe(true);
    expect(DEFAULT_T3K_PUBLISHABLE_KEY.startsWith('t3k_cs_')).toBe(false);
  });

  it('builds search query strings for NAM and IR formats', () => {
    const namQs = buildSearchQueryString({
      tab: 'search',
      query: '5150 III',
      format: 'nam',
      gear: 'pedal',
      sort: 'downloads-all-time',
      a2Only: true,
      page: 2,
      pageSize: 20,
    });
    expect(namQs).toContain('format=nam');
    expect(namQs).toContain('gears=pedal');
    expect(namQs).toContain('architecture=2');
    expect(namQs).toContain('sort=downloads-all-time');
    expect(namQs).toContain('page=2');

    const irQs = buildSearchQueryString({
      tab: 'search',
      query: 'mesa v30',
      format: 'ir',
      gear: 'amp',
      sort: 'trending',
      a2Only: true,
      page: 1,
      pageSize: 20,
    });
    expect(irQs).toContain('format=ir');
    expect(irQs).not.toContain('gears=');
    expect(irQs).not.toContain('architecture=');
  });

  it('normalizes tones with missing ids, null fields, and mixed string/object tags', () => {
    const tone = normalizeTone({
      id: 42,
      title: 'BE-100 Deluxe',
      description: null,
      gear: 'amp-cab',
      format: 'nam',
      license: null,
      user: { username: 'amalgam', display_name: null },
      makes: [{ name: 'Friedman' }],
      tags: ['plexi', { name: 'high-gain' }, ''],
      downloads_count: 2356,
      favorites_count: 47,
      is_favorite: false,
    });
    expect(tone.makes).toEqual(['Friedman']);
    expect(tone.tags).toEqual(['plexi', 'high-gain']);
    expect(isToneFullRig(tone)).toBe(true);
    expect(isToneIr(tone)).toBe(false);
    expect(formatGearBadge(tone.gear)).toBe('AMP+CAB');
  });

  it('normalizes models with null size and numeric or null architecture_version', () => {
    const a2 = normalizeModel({
      id: 101,
      name: 'Drive',
      size: null,
      model_url: 'https://www.tone3000.com/m/101',
      architecture_version: 2,
    });
    expect(a2.size).toBe('');
    expect(a2.architecture_version).toBe('2');

    const ir = normalizeModel({
      id: 102,
      name: 'Mesa 4x12',
      size: null,
      model_url: 'https://www.tone3000.com/m/102',
      architecture_version: null,
    });
    expect(ir.architecture_version).toBeNull();
    expect(tone3000SavedNamId(101)).toBe('t3k-nam-101');
    expect(tone3000SavedIrId(102)).toBe('t3k-ir-102');
  });

  it('serves in-memory audition NAM and IR assets without touching IndexedDB', async () => {
    const namJson = JSON.stringify({
      version: '0.5.4',
      architecture: 'WaveNet',
      config: { layers: [] },
      weights: [0.1, -0.2],
      metadata: { name: 'Audition Amp', gear_type: 'amp' },
    });
    registerAuditionNamJson('t3k-audition-nam-999', namJson, 'Audition Amp.nam');
    const loadedNam = await loadNamModelJson('t3k-audition-nam-999');
    expect(loadedNam?.json).toBe(namJson);
    expect(loadedNam?.meta.id).toBe('t3k-audition-nam-999');

    const irBytes = new Uint8Array([1, 2, 3, 4]).buffer;
    registerAuditionCabinetIr('t3k-audition-ir-888', irBytes);
    const loadedIr = await loadCabinetIrBytes('t3k-audition-ir-888');
    expect(loadedIr ? Array.from(new Uint8Array(loadedIr)) : []).toEqual([1, 2, 3, 4]);
  });
});
