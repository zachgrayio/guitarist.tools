import { isTauriRuntime } from './nativeRhythmBridge';

export const T3K_API_ORIGIN = 'https://www.tone3000.com';
/** Public OAuth 2.0 `client_id` for guitarist.tools (never a secret key). */
export const DEFAULT_T3K_PUBLISHABLE_KEY =
  (import.meta.env.VITE_T3K_PUBLISHABLE_KEY as string | undefined)?.trim() ||
  't3k_pub_GEG4qamWMa7h0NwM8zLG_Q3qTlYyW1yr';

const STORAGE_WEB_CONFIG = 'gt_t3k_web_config';
const STORAGE_WEB_TOKENS = 'gt_t3k_web_tokens';
const STORAGE_POPUP_FLAG = 'gt_t3k_popup_mode';
const OAUTH_CHANNEL = 'gt_t3k_oauth';
const REFRESH_MARGIN_MS = 60_000;

export type T3kTabId = 'search' | 'trending' | 'latest' | 'favorites' | 'downloaded';
export type T3kFormatFilter = 'nam' | 'ir';
export type T3kGearFilter = 'all' | 'amp' | 'amp-cab' | 'pedal' | 'outboard';
export type T3kSortOption = 'trending' | 'best-match' | 'downloads-all-time' | 'newest';

export interface T3kConfig {
  publishableKey: string;
  redirectUri: string;
}

export interface T3kUser {
  username: string;
  display_name: string | null;
}

export interface T3kTone {
  id: number;
  title: string;
  description: string | null;
  gear: string;
  format: string;
  license: string;
  user: T3kUser;
  makes: string[];
  tags: string[];
  a2_models_count: number;
  downloads_count: number;
  favorites_count: number;
  is_favorite: boolean;
}

export interface T3kModel {
  id: number;
  name: string;
  size: string;
  model_url: string;
  architecture_version: string | null;
}

export interface T3kPaginatedTones {
  data: T3kTone[];
  page: number;
  total_pages: number;
  total: number;
}

export interface T3kStatus {
  config: T3kConfig;
  signedIn: boolean;
  user: T3kUser | null;
}

export interface T3kFeedQuery {
  tab: T3kTabId;
  query: string;
  format: T3kFormatFilter;
  gear: T3kGearFilter;
  sort: T3kSortOption;
  a2Only: boolean;
  page: number;
  pageSize?: number;
}

export interface T3kSelectedToneResult {
  user: T3kUser;
  tone: T3kTone | null;
  models: T3kModel[];
}

interface WebTokens {
  access_token: string;
  refresh_token: string;
  expires_at: number;
}

interface RawToneApi {
  id?: number;
  title?: string | null;
  description?: string | null;
  gear?: string | null;
  format?: string | null;
  license?: string | null;
  user?: { username?: string | null; display_name?: string | null } | null;
  makes?: Array<string | { name?: string | null }> | null;
  tags?: Array<string | { name?: string | null }> | null;
  a2_models_count?: number | null;
  downloads_count?: number | null;
  favorites_count?: number | null;
  is_favorite?: boolean | null;
}

interface RawModelApi {
  id?: number;
  name?: string | null;
  size?: string | null;
  model_url?: string | null;
  architecture_version?: string | number | null;
}

export function isToneIr(tone: Pick<T3kTone, 'format' | 'gear'>): boolean {
  return tone.format.toLowerCase() === 'ir' || tone.gear.toLowerCase() === 'cab';
}

export function isToneFullRig(tone: Pick<T3kTone, 'gear'>): boolean {
  return tone.gear === 'amp-cab' || tone.gear === 'full-rig';
}

export function formatGearBadge(gear: string): string {
  switch (gear) {
    case 'amp':
      return 'AMP';
    case 'amp-cab':
    case 'full-rig':
      return 'AMP+CAB';
    case 'pedal':
      return 'PEDAL';
    case 'outboard':
      return 'OUTBOARD';
    case 'cab':
      return 'CAB IR';
    case 'space':
      return 'SPACE';
    default:
      return gear.toUpperCase();
  }
}

export function tone3000SavedNamId(modelId: number): string {
  return `t3k-nam-${modelId}`;
}

export function tone3000SavedIrId(modelId: number): string {
  return `t3k-ir-${modelId}`;
}

export function normalizeTone(raw: RawToneApi): T3kTone {
  const extractNames = (arr: Array<string | { name?: string | null }> | null | undefined): string[] =>
    (arr ?? [])
      .map((item) => (typeof item === 'string' ? item : (item?.name ?? '')))
      .map((s) => s.trim())
      .filter((s) => s.length > 0);

  return {
    id: Number(raw.id ?? 0),
    title: raw.title ?? '',
    description: raw.description ?? null,
    gear: raw.gear ?? '',
    format: raw.format ?? '',
    license: raw.license ?? '',
    user: {
      username: raw.user?.username ?? '',
      display_name: raw.user?.display_name ?? null,
    },
    makes: extractNames(raw.makes),
    tags: extractNames(raw.tags),
    a2_models_count: Number(raw.a2_models_count ?? 0),
    downloads_count: Number(raw.downloads_count ?? 0),
    favorites_count: Number(raw.favorites_count ?? 0),
    is_favorite: Boolean(raw.is_favorite),
  };
}

export function normalizeModel(raw: RawModelApi): T3kModel {
  const arch = raw.architecture_version;
  return {
    id: Number(raw.id ?? 0),
    name: raw.name ?? '',
    size: raw.size ?? '',
    model_url: raw.model_url ?? '',
    architecture_version: arch !== null && arch !== undefined && String(arch) !== '' ? String(arch) : null,
  };
}

export function buildSearchQueryString(req: T3kFeedQuery): string {
  const qs = new URLSearchParams();
  qs.set('page', String(Math.max(1, req.page)));
  qs.set('page_size', String(Math.min(50, Math.max(5, req.pageSize ?? 20))));
  qs.set('format', req.format);
  qs.set('sort', req.sort);
  if (req.query.trim()) qs.set('query', req.query.trim());
  if (req.format === 'nam') {
    if (req.gear !== 'all') qs.set('gears', req.gear);
    if (req.a2Only) qs.set('architecture', '2');
  }
  return qs.toString();
}

function base64UrlEncode(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/g, '');
}

function base64ToBytes(b64: string): Uint8Array {
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

async function sha256Base64Url(input: string): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(input));
  return base64UrlEncode(new Uint8Array(digest));
}

function defaultWebRedirectUri(): string {
  if (typeof window === 'undefined') return 'http://localhost:3001';
  return `${window.location.origin}${window.location.pathname}`;
}

function readWebConfig(): T3kConfig {
  const fallback: T3kConfig = {
    publishableKey: DEFAULT_T3K_PUBLISHABLE_KEY,
    redirectUri: defaultWebRedirectUri(),
  };
  try {
    const raw = window.localStorage.getItem(STORAGE_WEB_CONFIG);
    if (!raw) return fallback;
    const parsed = JSON.parse(raw) as Partial<T3kConfig>;
    return {
      publishableKey: parsed.publishableKey?.trim() || fallback.publishableKey,
      redirectUri: parsed.redirectUri?.trim() || fallback.redirectUri,
    };
  } catch {
    return fallback;
  }
}

function writeWebConfig(cfg: T3kConfig): T3kConfig {
  const clean: T3kConfig = {
    publishableKey: cfg.publishableKey.trim() || DEFAULT_T3K_PUBLISHABLE_KEY,
    redirectUri: cfg.redirectUri.trim() || defaultWebRedirectUri(),
  };
  try {
    window.localStorage.setItem(STORAGE_WEB_CONFIG, JSON.stringify(clean));
  } catch {
    // Ignore storage quota errors
  }
  return clean;
}

function readWebTokens(): WebTokens | null {
  try {
    const raw = window.localStorage.getItem(STORAGE_WEB_TOKENS);
    return raw ? (JSON.parse(raw) as WebTokens) : null;
  } catch {
    return null;
  }
}

function writeWebTokens(tokens: WebTokens): void {
  try {
    window.localStorage.setItem(STORAGE_WEB_TOKENS, JSON.stringify(tokens));
  } catch {
    // Ignore storage quota errors
  }
}

function clearWebTokens(): void {
  try {
    window.localStorage.removeItem(STORAGE_WEB_TOKENS);
  } catch {
    // Ignore
  }
}

/**
 * Call once at startup in `src/main.tsx`. If the current page load is a TONE3000 OAuth popup
 * callback (`?code=...&state=...`), relays the params back to the opener and closes the popup.
 */
export function handleWebOAuthCallbackIfPresent(): boolean {
  if (typeof window === 'undefined' || isTauriRuntime()) return false;
  const params = new URLSearchParams(window.location.search);
  const hasOAuth = params.has('code') || params.has('error') || params.get('canceled') === 'true';
  if (!hasOAuth) return false;
  const isPopup = Boolean(window.opener) || window.sessionStorage.getItem(STORAGE_POPUP_FLAG) === '1';
  if (!isPopup) return false;

  const payload = {
    type: 'gt_t3k_oauth_callback',
    code: params.get('code'),
    state: params.get('state'),
    error: params.get('error'),
    tone_id: params.get('tone_id'),
    canceled: params.get('canceled') === 'true',
  };
  try {
    window.opener?.postMessage(payload, window.location.origin);
  } catch {
    // Opener may be detached; BroadcastChannel handles it below.
  }
  try {
    const bc = new BroadcastChannel(OAUTH_CHANNEL);
    bc.postMessage(payload);
    bc.close();
  } catch {
    // BroadcastChannel unavailable
  }
  window.close();
  return true;
}

async function invokeTauri<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import('@tauri-apps/api/core');
  return invoke<T>(cmd, args);
}

async function webRefreshTokens(refreshToken: string, clientId: string): Promise<WebTokens> {
  const res = await fetch(`${T3K_API_ORIGIN}/api/v1/oauth/token`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({
      grant_type: 'refresh_token',
      refresh_token: refreshToken,
      client_id: clientId,
    }),
  });
  if (res.status === 400 || res.status === 401) {
    clearWebTokens();
    throw new Error('TONE3000 session expired. Please sign in again.');
  }
  if (!res.ok) throw new Error(`TONE3000 token refresh failed (HTTP ${res.status}).`);
  const data = (await res.json()) as { access_token: string; refresh_token: string; expires_in: number };
  const next: WebTokens = {
    access_token: data.access_token,
    refresh_token: data.refresh_token,
    expires_at: Date.now() + data.expires_in * 1000,
  };
  writeWebTokens(next);
  return next;
}

async function webAuthedFetch(urlOrPath: string, init?: RequestInit): Promise<Response> {
  const cfg = readWebConfig();
  let tokens = readWebTokens();
  if (!tokens) throw new Error('Not signed in to TONE3000.');
  if (Date.now() + REFRESH_MARGIN_MS >= tokens.expires_at) {
    tokens = await webRefreshTokens(tokens.refresh_token, cfg.publishableKey);
  }
  const fullUrl =
    urlOrPath.startsWith('https://') || urlOrPath.startsWith('http://')
      ? urlOrPath
      : `${T3K_API_ORIGIN}${urlOrPath.startsWith('/') ? urlOrPath : `/${urlOrPath}`}`;

  let res = await fetch(fullUrl, {
    ...init,
    headers: { ...init?.headers, Authorization: `Bearer ${tokens.access_token}` },
  });
  if (res.status === 401) {
    const refreshed = await webRefreshTokens(tokens.refresh_token, cfg.publishableKey);
    res = await fetch(fullUrl, {
      ...init,
      headers: { ...init?.headers, Authorization: `Bearer ${refreshed.access_token}` },
    });
  }
  if (res.status === 429) {
    throw new Error('TONE3000 rate limit reached — wait a moment and try again.');
  }
  if (!res.ok) {
    const text = (await res.text().catch(() => '')).trim().slice(0, 180);
    throw new Error(text ? `TONE3000 HTTP ${res.status}: ${text}` : `TONE3000 returned HTTP ${res.status}.`);
  }
  return res;
}

async function runWebOAuthPopup(extra: Record<string, string> = {}): Promise<{ user: T3kUser; toneId: string | null }> {
  const cfg = readWebConfig();
  if (!cfg.publishableKey) throw new Error('Enter your TONE3000 publishable key (t3k_pub_...) first.');
  if (cfg.publishableKey.startsWith('t3k_cs_')) {
    throw new Error('Use the Publishable Key (t3k_pub_...), never the Secret Key (t3k_cs_...).');
  }

  const verifier = base64UrlEncode(crypto.getRandomValues(new Uint8Array(32)));
  const state = base64UrlEncode(crypto.getRandomValues(new Uint8Array(16)));
  const challenge = await sha256Base64Url(verifier);

  const url = new URL(`${T3K_API_ORIGIN}/api/v1/oauth/authorize`);
  url.searchParams.set('client_id', cfg.publishableKey);
  url.searchParams.set('redirect_uri', cfg.redirectUri);
  url.searchParams.set('response_type', 'code');
  url.searchParams.set('code_challenge', challenge);
  url.searchParams.set('code_challenge_method', 'S256');
  url.searchParams.set('state', state);
  for (const [k, v] of Object.entries(extra)) url.searchParams.set(k, v);

  window.sessionStorage.setItem(STORAGE_POPUP_FLAG, '1');
  const popup = window.open(
    url.toString(),
    'gt_t3k_oauth',
    'width=520,height=720,resizable=yes,scrollbars=yes',
  );
  window.sessionStorage.removeItem(STORAGE_POPUP_FLAG);
  if (!popup) throw new Error('Popup blocked — allow popups for this site to sign in to TONE3000.');

  const callback = await new Promise<{
    code: string | null;
    state: string | null;
    error: string | null;
    tone_id: string | null;
    canceled: boolean;
  }>((resolve, reject) => {
    let settled = false;
    const bc = typeof BroadcastChannel !== 'undefined' ? new BroadcastChannel(OAUTH_CHANNEL) : null;
    const cleanup = () => {
      window.removeEventListener('message', onMsg);
      bc?.close();
      window.clearInterval(pollClosed);
    };
    const handlePayload = (data: unknown) => {
      if (settled || !data || typeof data !== 'object') return;
      const d = data as Record<string, unknown>;
      if (d.type !== 'gt_t3k_oauth_callback') return;
      settled = true;
      cleanup();
      resolve({
        code: typeof d.code === 'string' ? d.code : null,
        state: typeof d.state === 'string' ? d.state : null,
        error: typeof d.error === 'string' ? d.error : null,
        tone_id: typeof d.tone_id === 'string' ? d.tone_id : null,
        canceled: Boolean(d.canceled),
      });
    };
    const onMsg = (ev: MessageEvent) => {
      if (ev.origin === window.location.origin) handlePayload(ev.data);
    };
    window.addEventListener('message', onMsg);
    if (bc) bc.onmessage = (ev) => handlePayload(ev.data);
    const pollClosed = window.setInterval(() => {
      if (!settled && popup.closed) {
        settled = true;
        cleanup();
        reject(new Error('Sign-in window closed before completing.'));
      }
    }, 400);
  });

  if (callback.state !== state) throw new Error('OAuth state mismatch — please try signing in again.');
  if (callback.canceled) throw new Error('Sign-in canceled.');
  if (callback.error) throw new Error(`TONE3000 sign-in error: ${callback.error}`);
  if (!callback.code) throw new Error('Missing authorization code from TONE3000.');

  const tokenRes = await fetch(`${T3K_API_ORIGIN}/api/v1/oauth/token`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({
      grant_type: 'authorization_code',
      code: callback.code,
      code_verifier: verifier,
      redirect_uri: cfg.redirectUri,
      client_id: cfg.publishableKey,
    }),
  });
  if (!tokenRes.ok) {
    throw new Error(`TONE3000 token exchange failed (HTTP ${tokenRes.status}). Check your Redirect URI.`);
  }
  const tokenData = (await tokenRes.json()) as {
    access_token: string;
    refresh_token: string;
    expires_in: number;
  };
  writeWebTokens({
    access_token: tokenData.access_token,
    refresh_token: tokenData.refresh_token,
    expires_at: Date.now() + tokenData.expires_in * 1000,
  });

  const userRes = await webAuthedFetch('/api/v1/user');
  const user = (await userRes.json()) as T3kUser;
  return { user, toneId: callback.tone_id };
}

export async function getT3kStatus(): Promise<T3kStatus> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kStatus>('t3k_status');
  }
  const config = readWebConfig();
  if (!readWebTokens()) return { config, signedIn: false, user: null };
  try {
    const res = await webAuthedFetch('/api/v1/user');
    const user = (await res.json()) as T3kUser;
    return { config, signedIn: true, user };
  } catch {
    return { config, signedIn: false, user: null };
  }
}

export async function updateT3kConfig(config: T3kConfig): Promise<T3kConfig> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kConfig>('t3k_update_config', { config });
  }
  return writeWebConfig(config);
}

export async function signInT3k(): Promise<T3kUser> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kUser>('t3k_sign_in');
  }
  const { user } = await runWebOAuthPopup();
  return user;
}

export async function cancelT3kSignIn(): Promise<void> {
  if (isTauriRuntime()) {
    await invokeTauri('t3k_cancel_sign_in');
  }
}

export async function signOutT3k(): Promise<void> {
  if (isTauriRuntime()) {
    await invokeTauri('t3k_sign_out');
    return;
  }
  clearWebTokens();
}

export async function selectToneInBrowserT3k(format: T3kFormatFilter): Promise<T3kSelectedToneResult> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kSelectedToneResult>('t3k_select_tone', { format });
  }
  const { user, toneId } = await runWebOAuthPopup({
    prompt: 'select_tone',
    format,
    preview: 'true',
  });
  if (!toneId) return { user, tone: null, models: [] };
  const toneRes = await webAuthedFetch(`/api/v1/tones/${toneId}`);
  const tone = normalizeTone((await toneRes.json()) as RawToneApi);
  const models = await fetchT3kModels(tone.id, tone.a2_models_count > 0);
  return { user, tone, models };
}

export async function fetchT3kFeed(query: T3kFeedQuery): Promise<T3kPaginatedTones> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kPaginatedTones>('t3k_fetch_feed', { query });
  }
  if (query.tab === 'trending' || query.tab === 'latest') {
    const res = await webAuthedFetch(`/api/v1/tones/${query.tab}`);
    const body = (await res.json()) as { data?: RawToneApi[] };
    const tones = (body.data ?? []).map(normalizeTone);
    return { data: tones, page: 1, total_pages: 1, total: tones.length };
  }
  if (query.tab === 'favorites' || query.tab === 'downloaded') {
    const endpoint = query.tab === 'favorites' ? 'favorited' : 'downloaded';
    const qs = new URLSearchParams({ page: String(Math.max(1, query.page)), page_size: '20' });
    if (query.query.trim()) qs.set('query', query.query.trim());
    const res = await webAuthedFetch(`/api/v1/tones/${endpoint}?${qs.toString()}`);
    const body = (await res.json()) as { data?: RawToneApi[]; page?: number; total_pages?: number; total?: number };
    return {
      data: (body.data ?? []).map(normalizeTone),
      page: body.page ?? 1,
      total_pages: Math.max(1, body.total_pages ?? 1),
      total: body.total ?? 0,
    };
  }
  const res = await webAuthedFetch(`/api/v1/tones/search?${buildSearchQueryString(query)}`);
  const body = (await res.json()) as { data?: RawToneApi[]; page?: number; total_pages?: number; total?: number };
  return {
    data: (body.data ?? []).map(normalizeTone),
    page: body.page ?? 1,
    total_pages: Math.max(1, body.total_pages ?? 1),
    total: body.total ?? 0,
  };
}

export async function fetchT3kModels(toneId: number, includeA2: boolean): Promise<T3kModel[]> {
  if (isTauriRuntime()) {
    return invokeTauri<T3kModel[]>('t3k_fetch_models', { toneId, includeA2 });
  }
  const seen = new Set<number>();
  const out: T3kModel[] = [];
  const firstRes = await webAuthedFetch(`/api/v1/models?tone_id=${toneId}&page=1&page_size=50`);
  const first = (await firstRes.json()) as { data?: RawModelApi[] };
  for (const raw of first.data ?? []) {
    const m = normalizeModel(raw);
    if (!seen.has(m.id)) {
      seen.add(m.id);
      out.push(m);
    }
  }
  if (includeA2) {
    try {
      const a2Res = await webAuthedFetch(`/api/v1/models?tone_id=${toneId}&architecture=2&page=1&page_size=50`);
      const a2 = (await a2Res.json()) as { data?: RawModelApi[] };
      for (const raw of a2.data ?? []) {
        const m = normalizeModel(raw);
        if (!seen.has(m.id)) {
          seen.add(m.id);
          out.push(m);
        }
      }
    } catch {
      // Non-fatal if A2 listing fails
    }
  }
  return out;
}

export async function toggleT3kFavorite(toneId: number, favorite: boolean): Promise<boolean> {
  if (isTauriRuntime()) {
    return invokeTauri<boolean>('t3k_toggle_favorite', { toneId, favorite });
  }
  await webAuthedFetch(`/api/v1/tones/${toneId}/favorite`, { method: favorite ? 'PUT' : 'DELETE' });
  return favorite;
}

export async function downloadT3kModelBytes(modelUrl: string): Promise<ArrayBuffer> {
  if (isTauriRuntime()) {
    const file = await invokeTauri<{ bytesBase64: string }>('t3k_download_model', { modelUrl });
    const bytes = base64ToBytes(file.bytesBase64);
    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
  }
  const res = await webAuthedFetch(modelUrl);
  return res.arrayBuffer();
}
