import {
  BUNDLED_CABINET_IRS,
  findBundledCabinetIr,
  findBundledNamProfile,
  getBundledNamProfiles,
  parseNamProfileMetadata,
  type NamProfileMetadata,
  type Tone3000AssetRef,
} from '../domain/namBuiltins';

const DB_NAME = 'guitarist_tools_nam_library';
const DB_VERSION = 1;
const STORE_MODELS = 'namModels';
const STORE_IRS = 'cabinetIrs';

interface StoredNamRecord {
  id: string;
  meta: NamProfileMetadata;
  json: string;
}

export interface StoredIrMeta {
  id: string;
  name: string;
  shortName: string;
  character?: string;
  isBuiltIn?: boolean;
  byteLength?: number;
  tone3000?: Tone3000AssetRef;
}

interface StoredIrRecord {
  id: string;
  name: string;
  byteLength: number;
  data: ArrayBuffer;
  tone3000?: Tone3000AssetRef;
}

const bundledModelJsonCache = new Map<string, string>();
const bundledIrBytesCache = new Map<string, ArrayBuffer>();
const auditionModelCache = new Map<string, { meta: NamProfileMetadata; json: string }>();
const auditionIrCache = new Map<string, ArrayBuffer>();

/** Registers an in-memory `.nam` capture for live audition without persisting to IndexedDB. */
export function registerAuditionNamJson(
  id: string,
  json: string,
  fileName: string,
  tone3000?: Tone3000AssetRef,
): NamProfileMetadata {
  const parsed = parseNamProfileMetadata(json, fileName, id);
  const meta: NamProfileMetadata = tone3000 ? { ...parsed, tone3000 } : parsed;
  auditionModelCache.set(id, { meta, json });
  return meta;
}

/** Registers an in-memory `.wav` IR for live audition without persisting to IndexedDB. */
export function registerAuditionCabinetIr(id: string, data: ArrayBuffer): void {
  auditionIrCache.set(id, data.slice(0));
}

function resolvePublicAssetUrl(assetPath: string): string {
  const base = import.meta.env.BASE_URL || './';
  const normalizedBase = base.endsWith('/') ? base : `${base}/`;
  return `${normalizedBase}${assetPath.replace(/^\/+/, '')}`;
}

function openNamDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === 'undefined') {
      reject(new Error('IndexedDB is unavailable in this environment.'));
      return;
    }
    const req = indexedDB.open(DB_NAME, DB_VERSION);
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(STORE_MODELS)) {
        db.createObjectStore(STORE_MODELS, { keyPath: 'id' });
      }
      if (!db.objectStoreNames.contains(STORE_IRS)) {
        db.createObjectStore(STORE_IRS, { keyPath: 'id' });
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('Failed to open NAM library database.'));
  });
}

function makeId(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;
}

/** Saves raw `.nam` JSON into IndexedDB (used by file upload and TONE3000 Save Locally). */
export async function saveNamJson(
  json: string,
  fileName: string,
  explicitId?: string,
  tone3000?: Tone3000AssetRef,
): Promise<NamProfileMetadata> {
  const id = explicitId ?? makeId('nam');
  const parsed = parseNamProfileMetadata(json, fileName, id);
  const meta: NamProfileMetadata = tone3000 ? { ...parsed, tone3000 } : parsed;
  const db = await openNamDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE_MODELS, 'readwrite');
    tx.objectStore(STORE_MODELS).put({ id, meta, json } satisfies StoredNamRecord);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error('Failed to save .nam profile.'));
  });
  db.close();
  return meta;
}

/** Saves an uploaded `.nam` capture file into IndexedDB and returns its parsed metadata. */
export async function saveUploadedNamFile(file: File): Promise<NamProfileMetadata> {
  const json = await file.text();
  return saveNamJson(json, file.name);
}

/** Lists all available NAM profiles (user-uploaded captures + bundled MIT TONE3000 captures). */
export async function listNamProfiles(): Promise<NamProfileMetadata[]> {
  const builtIns = [...getBundledNamProfiles()];
  try {
    const db = await openNamDb();
    const custom = await new Promise<NamProfileMetadata[]>((resolve, reject) => {
      const tx = db.transaction(STORE_MODELS, 'readonly');
      const req = tx.objectStore(STORE_MODELS).getAll();
      req.onsuccess = () => {
        const records = (req.result as StoredNamRecord[]) ?? [];
        resolve(records.map((r) => r.meta));
      };
      req.onerror = () => reject(req.error);
    });
    db.close();
    return [...custom, ...builtIns];
  } catch {
    return builtIns;
  }
}

/** Retrieves the raw `.nam` JSON string for an audition, bundled, or IndexedDB capture. */
export async function loadNamModelJson(id: string): Promise<{ meta: NamProfileMetadata; json: string } | null> {
  const audition = auditionModelCache.get(id);
  if (audition) return audition;

  const bundled = findBundledNamProfile(id);
  if (bundled && bundled.assetPath) {
    let json = bundledModelJsonCache.get(id);
    if (!json) {
      const res = await fetch(resolvePublicAssetUrl(bundled.assetPath));
      if (!res.ok) return null;
      json = await res.text();
      bundledModelJsonCache.set(id, json);
    }
    return { meta: bundled, json };
  }

  try {
    const db = await openNamDb();
    const record = await new Promise<StoredNamRecord | undefined>((resolve, reject) => {
      const tx = db.transaction(STORE_MODELS, 'readonly');
      const req = tx.objectStore(STORE_MODELS).get(id);
      req.onsuccess = () => resolve(req.result as StoredNamRecord | undefined);
      req.onerror = () => reject(req.error);
    });
    db.close();
    return record ? { meta: record.meta, json: record.json } : null;
  } catch {
    return null;
  }
}

/** Deletes a user-uploaded `.nam` capture from IndexedDB. */
export async function deleteUploadedNamProfile(id: string): Promise<void> {
  const db = await openNamDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE_MODELS, 'readwrite');
    tx.objectStore(STORE_MODELS).delete(id);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
  });
  db.close();
}

/** Saves raw `.wav` IR bytes into IndexedDB (used by file upload and TONE3000 Save Locally). */
export async function saveCabinetIrBytes(
  data: ArrayBuffer,
  fileName: string,
  explicitId?: string,
  tone3000?: Tone3000AssetRef,
): Promise<StoredIrMeta> {
  const id = explicitId ?? makeId('ir');
  const cleanName = fileName.replace(/\.(wav|flac|aiff?)$/i, '');
  const record: StoredIrRecord = {
    id,
    name: cleanName,
    byteLength: data.byteLength,
    data: data.slice(0),
    ...(tone3000 ? { tone3000 } : {}),
  };
  const db = await openNamDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE_IRS, 'readwrite');
    tx.objectStore(STORE_IRS).put(record);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error ?? new Error('Failed to save cabinet IR.'));
  });
  db.close();
  return {
    id: record.id,
    name: record.name,
    shortName: record.name.length > 16 ? `${record.name.slice(0, 15)}…` : record.name,
    byteLength: record.byteLength,
    isBuiltIn: false,
    ...(record.tone3000 ? { tone3000: record.tone3000 } : {}),
  };
}

/** Saves an uploaded `.wav` speaker cabinet Impulse Response (IR) into IndexedDB. */
export async function saveUploadedCabinetIr(file: File): Promise<StoredIrMeta> {
  const data = await file.arrayBuffer();
  return saveCabinetIrBytes(data, file.name);
}

/** Lists all speaker cabinet IRs (bundled real `.wav` IRs + user-uploaded `.wav` IRs). */
export async function listCabinetIrs(): Promise<StoredIrMeta[]> {
  const builtIns: StoredIrMeta[] = BUNDLED_CABINET_IRS.map((ir) => ({
    id: ir.id,
    name: ir.name,
    shortName: ir.shortName,
    character: ir.character,
    isBuiltIn: true,
  }));

  try {
    const db = await openNamDb();
    const custom = await new Promise<StoredIrMeta[]>((resolve, reject) => {
      const tx = db.transaction(STORE_IRS, 'readonly');
      const req = tx.objectStore(STORE_IRS).getAll();
      req.onsuccess = () => {
        const recs = (req.result as StoredIrRecord[]) ?? [];
        resolve(
          recs.map((r) => ({
            id: r.id,
            name: r.name,
            shortName: r.name.length > 16 ? `${r.name.slice(0, 15)}…` : r.name,
            byteLength: r.byteLength,
            isBuiltIn: false,
            ...(r.tone3000 ? { tone3000: r.tone3000 } : {}),
          })),
        );
      };
      req.onerror = () => reject(req.error);
    });
    db.close();
    return [...custom, ...builtIns];
  } catch {
    return builtIns;
  }
}

/** Loads raw `.wav` bytes for an audition, bundled, or uploaded cabinet IR. */
export async function loadCabinetIrBytes(id: string): Promise<ArrayBuffer | null> {
  const audition = auditionIrCache.get(id);
  if (audition) return audition.slice(0);

  const bundled = findBundledCabinetIr(id);
  if (bundled) {
    let cached = bundledIrBytesCache.get(id);
    if (!cached) {
      const res = await fetch(resolvePublicAssetUrl(bundled.assetPath));
      if (!res.ok) return null;
      cached = await res.arrayBuffer();
      bundledIrBytesCache.set(id, cached);
    }
    return cached.slice(0);
  }

  try {
    const db = await openNamDb();
    const rec = await new Promise<StoredIrRecord | undefined>((resolve, reject) => {
      const tx = db.transaction(STORE_IRS, 'readonly');
      const req = tx.objectStore(STORE_IRS).get(id);
      req.onsuccess = () => resolve(req.result as StoredIrRecord | undefined);
      req.onerror = () => reject(req.error);
    });
    db.close();
    return rec ? rec.data.slice(0) : null;
  } catch {
    return null;
  }
}

export async function deleteCabinetIr(id: string): Promise<void> {
  const db = await openNamDb();
  await new Promise<void>((resolve, reject) => {
    const tx = db.transaction(STORE_IRS, 'readwrite');
    tx.objectStore(STORE_IRS).delete(id);
    tx.oncomplete = () => resolve();
    tx.onerror = () => reject(tx.error);
  });
  db.close();
}
