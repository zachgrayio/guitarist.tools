import { useCallback, useEffect, useState } from 'react';
import type { PedalboardConfig } from '../../domain/pedalboard';
import {
  registerAuditionCabinetIr,
  registerAuditionNamJson,
  saveCabinetIrBytes,
  saveNamJson,
} from '../../audio/namLibraryDb';
import {
  cancelT3kSignIn,
  downloadT3kModelBytes,
  fetchT3kFeed,
  fetchT3kModels,
  formatGearBadge,
  getT3kStatus,
  isToneFullRig,
  isToneIr,
  selectToneInBrowserT3k,
  signInT3k,
  signOutT3k,
  toggleT3kFavorite,
  tone3000SavedIrId,
  tone3000SavedNamId,
  updateT3kConfig,
  type T3kConfig,
  type T3kFormatFilter,
  type T3kGearFilter,
  type T3kModel,
  type T3kSortOption,
  type T3kTabId,
  type T3kTone,
  type T3kUser,
} from '../../audio/tone3000Client';
import { Badge, Button, ModalDialog } from '../ui/Primitives';
import styles from './Tone3000Modal.module.css';

interface Tone3000ModalProps {
  open: boolean;
  initialFormat: T3kFormatFilter;
  board: PedalboardConfig;
  savedNamIds: Set<string>;
  savedIrIds: Set<string>;
  onChangeBoard: (next: PedalboardConfig) => void;
  onLibraryChanged: () => Promise<void>;
  onClose: () => void;
}

const TABS: Array<{ id: T3kTabId; label: string }> = [
  { id: 'search', label: 'Search' },
  { id: 'trending', label: 'Trending' },
  { id: 'latest', label: 'Latest' },
  { id: 'favorites', label: 'Favorites' },
  { id: 'downloaded', label: 'History' },
];

const GEARS: Array<{ id: T3kGearFilter; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'amp', label: 'Amp' },
  { id: 'amp-cab', label: 'Amp+Cab' },
  { id: 'pedal', label: 'Pedal' },
  { id: 'outboard', label: 'Outboard' },
];

const SORTS: Array<{ id: T3kSortOption; label: string }> = [
  { id: 'trending', label: 'Trending' },
  { id: 'best-match', label: 'Best Match' },
  { id: 'downloads-all-time', label: 'Downloads' },
  { id: 'newest', label: 'Newest' },
];

export function Tone3000Modal({
  open,
  initialFormat,
  board,
  savedNamIds,
  savedIrIds,
  onChangeBoard,
  onLibraryChanged,
  onClose,
}: Tone3000ModalProps) {
  const [config, setConfig] = useState<T3kConfig>({ publishableKey: '', redirectUri: '' });
  const [showSettings, setShowSettings] = useState(false);
  const [user, setUser] = useState<T3kUser | null>(null);
  const [authBusy, setAuthBusy] = useState(false);
  const [authError, setAuthError] = useState<string | null>(null);

  const [tab, setTab] = useState<T3kTabId>('search');
  const [query, setQuery] = useState('');
  const [format, setFormat] = useState<T3kFormatFilter>(initialFormat);
  const [gear, setGear] = useState<T3kGearFilter>('all');
  const [sort, setSort] = useState<T3kSortOption>('trending');
  const [a2Only, setA2Only] = useState(false);
  const [page, setPage] = useState(1);

  const [tones, setTones] = useState<T3kTone[]>([]);
  const [totalPages, setTotalPages] = useState(1);
  const [total, setTotal] = useState(0);
  const [loadingFeed, setLoadingFeed] = useState(false);
  const [feedError, setFeedError] = useState<string | null>(null);

  const [selectedToneId, setSelectedToneId] = useState<number | null>(null);
  const [modelsByTone, setModelsByTone] = useState<Record<number, T3kModel[]>>({});
  const [loadingModelsId, setLoadingModelsId] = useState<number | null>(null);
  const [modelsError, setModelsError] = useState<string | null>(null);

  const [busyModelId, setBusyModelId] = useState<number | null>(null);
  const [auditioning, setAuditioning] = useState<{
    modelId: number;
    label: string;
    prevNam: PedalboardConfig['nam'];
  } | null>(null);

  const loadModels = useCallback(
    async (tone: T3kTone) => {
      setSelectedToneId(tone.id);
      setModelsError(null);
      if (modelsByTone[tone.id]) return;
      setLoadingModelsId(tone.id);
      try {
        const list = await fetchT3kModels(tone.id, tone.a2_models_count > 0);
        setModelsByTone((prev) => ({ ...prev, [tone.id]: list }));
      } catch (err) {
        setModelsError(err instanceof Error ? err.message : String(err));
      } finally {
        setLoadingModelsId((cur) => (cur === tone.id ? null : cur));
      }
    },
    [modelsByTone],
  );

  const runFeed = useCallback(
    async (opts?: {
      nextTab?: T3kTabId;
      nextPage?: number;
      nextFormat?: T3kFormatFilter;
      nextGear?: T3kGearFilter;
      nextSort?: T3kSortOption;
      nextA2?: boolean;
      nextQuery?: string;
    }) => {
      const t = opts?.nextTab ?? tab;
      const p = opts?.nextPage ?? page;
      const f = opts?.nextFormat ?? format;
      const g = opts?.nextGear ?? gear;
      const s = opts?.nextSort ?? sort;
      const a2 = opts?.nextA2 ?? a2Only;
      const q = opts?.nextQuery ?? query;
      setLoadingFeed(true);
      setFeedError(null);
      try {
        const res = await fetchT3kFeed({
          tab: t,
          query: q,
          format: f,
          gear: g,
          sort: s,
          a2Only: a2,
          page: p,
          pageSize: 20,
        });
        setTones(res.data);
        setPage(res.page);
        setTotalPages(Math.max(1, res.total_pages));
        setTotal(res.total);
        const first = res.data[0];
        if (first) {
          void loadModels(first);
        } else {
          setSelectedToneId(null);
        }
      } catch (err) {
        setFeedError(err instanceof Error ? err.message : String(err));
      } finally {
        setLoadingFeed(false);
      }
    },
    [a2Only, format, gear, loadModels, page, query, sort, tab],
  );

  useEffect(() => {
    if (!open) return;
    let active = true;
    void getT3kStatus().then((st) => {
      if (!active) return;
      setFormat(initialFormat);
      setPage(1);
      setConfig(st.config);
      setUser(st.signedIn ? st.user : null);
      if (st.signedIn && st.user) {
        void runFeed({ nextTab: 'search', nextPage: 1, nextFormat: initialFormat });
      }
    });
    return () => {
      active = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [initialFormat, open]);

  const handleSaveConfig = async () => {
    setAuthError(null);
    try {
      const saved = await updateT3kConfig(config);
      setConfig(saved);
      setShowSettings(false);
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSignIn = async () => {
    setAuthBusy(true);
    setAuthError(null);
    try {
      await updateT3kConfig(config);
      const u = await signInT3k();
      setUser(u);
      setShowSettings(false);
      void runFeed({ nextTab: tab, nextPage: 1 });
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : String(err));
    } finally {
      setAuthBusy(false);
    }
  };

  const handleSelectInBrowser = async () => {
    setAuthBusy(true);
    setAuthError(null);
    try {
      await updateT3kConfig(config);
      const res = await selectToneInBrowserT3k(format);
      setUser(res.user);
      if (res.tone) {
        const picked = res.tone;
        setModelsByTone((prev) => ({ ...prev, [picked.id]: res.models }));
        setTones((prev) => (prev.some((t) => t.id === picked.id) ? prev : [picked, ...prev]));
        setSelectedToneId(picked.id);
      }
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : String(err));
    } finally {
      setAuthBusy(false);
    }
  };

  const handleSignOut = async () => {
    await signOutT3k();
    setUser(null);
    setTones([]);
    setSelectedToneId(null);
    setModelsByTone({});
  };

  const handleAuditionOrSave = async (tone: T3kTone, model: T3kModel, savePermanently: boolean) => {
    setBusyModelId(model.id);
    setModelsError(null);
    try {
      const bytes = await downloadT3kModelBytes(model.model_url);
      const isIr = isToneIr(tone);
      const displayName = `${tone.title} — ${model.name}`;
      const assetRef = {
        tone_id: tone.id,
        model_id: model.id,
        tone_title: tone.title,
        model_name: model.name,
        creator: tone.user?.username ?? '',
        format: tone.format || (isIr ? 'ir' : 'nam'),
        download_url: model.model_url || null,
      };

      if (isIr) {
        if (savePermanently) {
          const saved = await saveCabinetIrBytes(
            bytes,
            `${displayName}.wav`,
            tone3000SavedIrId(model.id),
            assetRef,
          );
          await onLibraryChanged();
          onChangeBoard({
            ...board,
            nam: {
              ...board.nam,
              cabEnabled: true,
              activeIrId: saved.id,
              activeIrName: saved.name,
              irTone3000: assetRef,
            },
          });
          setAuditioning(null);
        } else {
          const auditionId = `t3k-audition-ir-${model.id}`;
          registerAuditionCabinetIr(auditionId, bytes);
          setAuditioning((prev) => ({
            modelId: model.id,
            label: displayName,
            prevNam: prev?.prevNam ?? board.nam,
          }));
          onChangeBoard({
            ...board,
            nam: {
              ...board.nam,
              cabEnabled: true,
              activeIrId: auditionId,
              activeIrName: displayName,
              irTone3000: assetRef,
            },
          });
        }
      } else {
        const json = new TextDecoder().decode(bytes);
        const fullRig = isToneFullRig(tone);
        if (savePermanently) {
          const meta = await saveNamJson(
            json,
            `${displayName}.nam`,
            tone3000SavedNamId(model.id),
            assetRef,
          );
          await onLibraryChanged();
          onChangeBoard({
            ...board,
            nam: {
              ...board.nam,
              enabled: true,
              activeProfileId: meta.id,
              activeProfileName: meta.name,
              modelTone3000: assetRef,
              cabEnabled: fullRig ? false : board.nam.cabEnabled,
            },
          });
          setAuditioning(null);
        } else {
          const auditionId = `t3k-audition-nam-${model.id}`;
          const meta = registerAuditionNamJson(auditionId, json, `${displayName}.nam`, assetRef);
          setAuditioning((prev) => ({
            modelId: model.id,
            label: displayName,
            prevNam: prev?.prevNam ?? board.nam,
          }));
          onChangeBoard({
            ...board,
            nam: {
              ...board.nam,
              enabled: true,
              activeProfileId: meta.id,
              activeProfileName: displayName,
              modelTone3000: assetRef,
              cabEnabled: fullRig ? false : board.nam.cabEnabled,
            },
          });
        }
      }
    } catch (err) {
      setModelsError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyModelId(null);
    }
  };

  const handleRevertAudition = () => {
    if (!auditioning) return;
    onChangeBoard({ ...board, nam: auditioning.prevNam });
    setAuditioning(null);
  };

  const handleToggleFavorite = async (tone: T3kTone) => {
    try {
      const nextFav = await toggleT3kFavorite(tone.id, !tone.is_favorite);
      setTones((prev) =>
        prev.map((t) =>
          t.id === tone.id
            ? {
                ...t,
                is_favorite: nextFav,
                favorites_count: Math.max(0, t.favorites_count + (nextFav ? 1 : -1)),
              }
            : t,
        ),
      );
    } catch (err) {
      setModelsError(err instanceof Error ? err.message : String(err));
    }
  };

  const selectedTone = tones.find((t) => t.id === selectedToneId) ?? null;
  const selectedModels = selectedTone ? (modelsByTone[selectedTone.id] ?? []) : [];

  return (
    <ModalDialog open={open} title="TONE3000 Library" size="xl" onClose={onClose}>
      <div className={styles.shell}>
        <div className={styles.headerBar}>
          <div className={styles.tabs} role="tablist" aria-label="TONE3000 views">
            {TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                className={`${styles.tabBtn} ${tab === t.id ? styles.tabBtnActive : ''}`}
                onClick={() => {
                  setTab(t.id);
                  setPage(1);
                  if (user) void runFeed({ nextTab: t.id, nextPage: 1 });
                }}
              >
                {t.label}
              </button>
            ))}
          </div>

          <div className={styles.accountRow}>
            {user && !authBusy && (
              <Button variant="secondary" size="sm" onClick={() => void handleSelectInBrowser()}>
                Pick in Browser…
              </Button>
            )}
            {user ? (
              <>
                <span className={styles.userTag}>@{user.username}</span>
                <Button variant="ghost" size="sm" onClick={() => void handleSignOut()}>
                  Sign Out
                </Button>
              </>
            ) : authBusy ? (
              <Button variant="secondary" size="sm" onClick={() => void cancelT3kSignIn()}>
                Cancel Sign-In
              </Button>
            ) : (
              <Button variant="primary" size="sm" onClick={() => void handleSignIn()}>
                Sign In
              </Button>
            )}
            <Button variant="ghost" size="sm" onClick={() => setShowSettings((v) => !v)}>
              API Key
            </Button>
          </div>
        </div>

        {showSettings && (
          <div className={styles.settingsBox}>
            <label className={styles.settingsField}>
              <span>Publishable Key (t3k_pub_…, never a secret key)</span>
              <input
                type="text"
                className={styles.textInput}
                value={config.publishableKey}
                onChange={(e) => setConfig((c) => ({ ...c, publishableKey: e.target.value }))}
              />
            </label>
            <label className={styles.settingsField}>
              <span>Redirect URI</span>
              <input
                type="text"
                className={styles.textInput}
                value={config.redirectUri}
                onChange={(e) => setConfig((c) => ({ ...c, redirectUri: e.target.value }))}
              />
            </label>
            <Button variant="primary" size="sm" onClick={() => void handleSaveConfig()}>
              Save
            </Button>
          </div>
        )}

        {auditioning && (
          <div className={styles.auditionBanner}>
            <span>Auditioning Live: {auditioning.label}</span>
            <Button variant="secondary" size="sm" onClick={handleRevertAudition}>
              Revert to Previous
            </Button>
          </div>
        )}

        {!user ? (
          <div className={styles.signInBox}>
            <p className={styles.muted}>
              Connect your free TONE3000 account via OAuth PKCE to search NAM captures &amp; Cabinet IRs,
              audition them live, and save favorites into your local library.
            </p>
            {authError && (
              <div className={styles.errorBar} role="alert">
                {authError}
              </div>
            )}
            <Button variant="primary" disabled={authBusy} onClick={() => void handleSignIn()}>
              {authBusy ? 'Waiting for Browser Sign-In…' : 'Sign In with TONE3000'}
            </Button>
          </div>
        ) : (
          <>
            {tab === 'search' && (
              <div className={styles.filterBar}>
                <form
                  className={styles.filterRow}
                  onSubmit={(e) => {
                    e.preventDefault();
                    setPage(1);
                    void runFeed({ nextPage: 1 });
                  }}
                >
                  <input
                    type="search"
                    aria-label="Search TONE3000"
                    className={`${styles.textInput} ${styles.searchInput}`}
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                  />
                  <Button type="submit" variant="primary" size="sm">
                    Search
                  </Button>

                  <div className={styles.pillGroup} role="group" aria-label="Format">
                    {(['nam', 'ir'] as const).map((fmt) => (
                      <button
                        key={fmt}
                        type="button"
                        className={`${styles.pill} ${format === fmt ? styles.pillActive : ''}`}
                        onClick={() => {
                          setFormat(fmt);
                          setPage(1);
                          void runFeed({ nextFormat: fmt, nextPage: 1 });
                        }}
                      >
                        {fmt === 'nam' ? 'NAM' : 'CAB IR'}
                      </button>
                    ))}
                  </div>

                  <select
                    aria-label="Sort tones"
                    className={styles.textInput}
                    value={sort}
                    onChange={(e) => {
                      const next = e.target.value as T3kSortOption;
                      setSort(next);
                      setPage(1);
                      void runFeed({ nextSort: next, nextPage: 1 });
                    }}
                  >
                    {SORTS.map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.label}
                      </option>
                    ))}
                  </select>
                </form>

                {format === 'nam' && (
                  <div className={styles.filterRow}>
                    <div className={styles.pillGroup} role="group" aria-label="Gear type">
                      {GEARS.map((g) => (
                        <button
                          key={g.id}
                          type="button"
                          className={`${styles.pill} ${gear === g.id ? styles.pillActive : ''}`}
                          onClick={() => {
                            setGear(g.id);
                            setPage(1);
                            void runFeed({ nextGear: g.id, nextPage: 1 });
                          }}
                        >
                          {g.label}
                        </button>
                      ))}
                    </div>
                    <label className={styles.checkboxLabel}>
                      <input
                        type="checkbox"
                        checked={a2Only}
                        onChange={(e) => {
                          setA2Only(e.target.checked);
                          setPage(1);
                          void runFeed({ nextA2: e.target.checked, nextPage: 1 });
                        }}
                      />
                      NAM A2 Only
                    </label>
                  </div>
                )}
              </div>
            )}

            {(tab === 'favorites' || tab === 'downloaded') && (
              <form
                className={styles.filterRow}
                onSubmit={(e) => {
                  e.preventDefault();
                  setPage(1);
                  void runFeed({ nextPage: 1 });
                }}
              >
                <input
                  type="search"
                  aria-label="Filter library"
                  className={`${styles.textInput} ${styles.searchInput}`}
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                />
                <Button type="submit" variant="secondary" size="sm">
                  Filter
                </Button>
              </form>
            )}

            {feedError && (
              <div className={styles.errorBar} role="alert">
                <span>{feedError}</span>
                <Button variant="secondary" size="sm" onClick={() => void handleSelectInBrowser()}>
                  Browse in Browser
                </Button>
              </div>
            )}

            <div className={styles.panes}>
              <div className={styles.leftPane}>
                <div className={styles.scrollList}>
                  {loadingFeed ? (
                    <p className={styles.muted}>Loading from TONE3000…</p>
                  ) : tones.length === 0 ? (
                    <p className={styles.muted}>No tones found.</p>
                  ) : (
                    tones.map((tone) => (
                      <button
                        key={tone.id}
                        type="button"
                        className={`${styles.toneCard} ${selectedToneId === tone.id ? styles.toneCardSelected : ''}`}
                        onClick={() => void loadModels(tone)}
                      >
                        <div className={styles.toneCardTop}>
                          <span className={styles.toneTitle}>{tone.title}</span>
                          <Badge tone={isToneIr(tone) ? 'info' : 'neutral'}>{formatGearBadge(tone.gear)}</Badge>
                        </div>
                        <span className={styles.toneMeta}>
                          @{tone.user.username} · {tone.downloads_count} dl · {tone.favorites_count} fav
                        </span>
                      </button>
                    ))
                  )}
                </div>

                {tab !== 'trending' && tab !== 'latest' && (
                  <div className={styles.pagination}>
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={page <= 1 || loadingFeed}
                      onClick={() => void runFeed({ nextPage: Math.max(1, page - 1) })}
                    >
                      Prev
                    </Button>
                    <span>
                      Page {page} / {totalPages} ({total})
                    </span>
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={page >= totalPages || loadingFeed}
                      onClick={() => void runFeed({ nextPage: page + 1 })}
                    >
                      Next
                    </Button>
                  </div>
                )}
              </div>

              <div className={styles.rightPane}>
                {!selectedTone ? (
                  <p className={styles.muted}>Select a tone to audition or save its models locally.</p>
                ) : (
                  <>
                    <div className={styles.detailHeader}>
                      <div>
                        <h3 className={styles.detailTitle}>{selectedTone.title}</h3>
                        <span className={styles.toneMeta}>
                          by {selectedTone.user.display_name || selectedTone.user.username} (@
                          {selectedTone.user.username})
                          {isToneFullRig(selectedTone) ? ' · Full Rig (includes cab)' : ''}
                        </span>
                      </div>
                      <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => void handleToggleFavorite(selectedTone)}
                      >
                        {selectedTone.is_favorite ? '★ Favorited' : '☆ Favorite'}
                      </Button>
                    </div>

                    {selectedTone.description && (
                      <p className={styles.detailDesc}>{selectedTone.description.slice(0, 220)}</p>
                    )}

                    {(selectedTone.makes.length > 0 || selectedTone.tags.length > 0) && (
                      <div className={styles.tagRow}>
                        {selectedTone.makes.slice(0, 4).map((m) => (
                          <Badge key={m} tone="neutral">
                            {m}
                          </Badge>
                        ))}
                        {selectedTone.tags.slice(0, 5).map((tag) => (
                          <span key={tag}>#{tag}</span>
                        ))}
                      </div>
                    )}

                    {modelsError && (
                      <div className={styles.errorBar} role="alert">
                        {modelsError}
                      </div>
                    )}

                    <div className={styles.scrollList}>
                      {loadingModelsId === selectedTone.id ? (
                        <p className={styles.muted}>Loading models…</p>
                      ) : selectedModels.length === 0 ? (
                        <p className={styles.muted}>No downloadable models for this tone.</p>
                      ) : (
                        selectedModels.map((model) => {
                          const isBusy = busyModelId === model.id;
                          const isAud = auditioning?.modelId === model.id;
                          const isSaved = isToneIr(selectedTone)
                            ? savedIrIds.has(tone3000SavedIrId(model.id))
                            : savedNamIds.has(tone3000SavedNamId(model.id));
                          const metaParts = [
                            model.size ? model.size.toUpperCase() : null,
                            model.architecture_version ? `A${model.architecture_version}` : null,
                          ].filter(Boolean);
                          return (
                            <div
                              key={model.id}
                              className={`${styles.modelRow} ${isAud ? styles.modelRowAuditioning : ''}`}
                            >
                              <div className={styles.modelInfo}>
                                <span className={styles.modelName}>{model.name}</span>
                                {metaParts.length > 0 && (
                                  <span className={styles.modelMeta}>{metaParts.join(' · ')}</span>
                                )}
                              </div>
                              <div className={styles.modelActions}>
                                <Button
                                  variant={isAud ? 'primary' : 'secondary'}
                                  size="sm"
                                  disabled={isBusy}
                                  onClick={() => void handleAuditionOrSave(selectedTone, model, false)}
                                >
                                  {isBusy ? 'Loading…' : isAud ? 'Auditioning' : 'Audition'}
                                </Button>
                                <Button
                                  variant={isSaved ? 'ghost' : 'primary'}
                                  size="sm"
                                  disabled={isBusy}
                                  onClick={() => void handleAuditionOrSave(selectedTone, model, true)}
                                >
                                  {isSaved ? 'Saved ✓' : 'Save'}
                                </Button>
                              </div>
                            </div>
                          );
                        })
                      )}
                    </div>
                  </>
                )}
              </div>
            </div>
          </>
        )}
      </div>
    </ModalDialog>
  );
}
