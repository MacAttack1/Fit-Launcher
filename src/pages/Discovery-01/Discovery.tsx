import { createSignal, For, Suspense, createResource, lazy, createMemo, createEffect, Show, onMount, onCleanup } from 'solid-js';
import type { Game } from '../../bindings';

/** Payload of the backend's "catalog-rebuild-progress" event. */
type CatalogRebuildProgress = { stage: string; games: number; message: string };
import { commands } from '../../bindings';
import { RefreshCw, Sparkles, LayoutGrid, ChevronDown } from 'lucide-solid';
import { useToast } from 'solid-notifications';
import LoadingPage from '../LoadingPage-01/LoadingPage';
import { GamesCacheApi } from '../../api/cache/api';
import { LibraryApi } from '../../api/library/api';
import FilterBar from '../../components/FilterBar/FilterBar';
import { FilterState, DEFAULT_FILTER_STATE, SizeRange } from '../../types/filters';
import { getAllGenres, getSizeRange, filterGames, getGenreCounts, sortGames, SORT_OPTIONS, type SortMode } from '../../helpers/gameFilters';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { rememberScroll } from '../../services/scrollMemory';

const LazyDiscoveryRow = lazy(() => import("./Discovery-Components/DiscoveryRow"));

const gameCacheInst = new GamesCacheApi();
const libraryInst = new LibraryApi();
const [filters, setFilters] = createSignal<FilterState>(DEFAULT_FILTER_STATE);
const [currentPage, setCurrentPage] = createSignal(1);
type DiscoveryMode = 'featured' | 'all';
const [mode, setMode] = createSignal<DiscoveryMode>('featured');
const [sortMode, setSortMode] = createSignal<SortMode>('default');
const [showAllGenres, setShowAllGenres] = createSignal(false);
const GENRE_CHIP_LIMIT = 14;

const itemsPerPage = () => mode() === 'all' ? 20 : 10;
const DEFAULT_SIZE_RANGE: SizeRange = { min: 0, max: 600 * 1024 * 1024 * 1024 };

// Fetcher for createResource
async function fetchDiscoveryData(which: DiscoveryMode) {
  const [resultGame, downloadLaterList] = await Promise.all([
    which === 'all' ? commands.getAllGames() : gameCacheInst.getDiscoveryGames(),
    libraryInst.getGamesToDownload()
  ]);

  const toDownloadLater = new Set(downloadLaterList.map(g => g.title));

  if (resultGame.status === "ok") {

    const games = await gameCacheInst.removeNSFW(resultGame.data);

    return { games, toDownloadLater };
  }
  return { games: [] as Game[], toDownloadLater };
}

export default function DiscoveryPage() {
  const [data, { refetch }] = createResource(mode, fetchDiscoveryData);
  const { notify } = useToast();
  const [rebuilding, setRebuilding] = createSignal(false);
  const [rebuildStatus, setRebuildStatus] = createSignal<CatalogRebuildProgress | null>(null);

  const rebuildIndex = async () => {
    if (rebuilding()) return;
    setRebuilding(true);
    setRebuildStatus({ stage: 'sitemaps', games: 0, message: 'Starting...' });
    try {
      const res = await commands.rebuildFullCatalog();
      if (res.status === 'error') {
        notify(`Rebuild failed: ${JSON.stringify(res.error)}`, { type: 'error' });
        return;
      }
      notify(`Index rebuilt: ${res.data} games`, { type: 'success' });
      gameCacheInst.clearCache('discovery');
      setFilters(DEFAULT_FILTER_STATE);
      setCurrentPage(1);
      if (mode() === 'all') refetch();
      else setMode('all');
    } catch (err) {
      notify(`Rebuild failed: ${err}`, { type: 'error' });
    } finally {
      setRebuilding(false);
      setRebuildStatus(null);
    }
  };

  const switchMode = (next: DiscoveryMode) => {
    if (mode() === next) return;
    setFilters(DEFAULT_FILTER_STATE);
    setCurrentPage(1);
    setMode(next);
    scrollElement?.scrollTo({ top: 0, behavior: 'instant' });
  };
  const [scrollBehavior, setScrollBehavior] = createSignal<ScrollBehavior>('auto');
  let scrollElement!: HTMLDivElement;

  onMount(() => {
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    listen('discovery-ready', () => {
      if (disposed) return;
      gameCacheInst.clearCache('discovery');
      refetch();
    }).then(fn => {
      if (disposed) fn();
      else unlisten = fn;
    }).catch(error => console.warn("Could not listen for Discovery updates:", error));
    let unlistenProgress: UnlistenFn | undefined;
    listen<CatalogRebuildProgress>('catalog-rebuild-progress', e => {
      if (!disposed) setRebuildStatus(e.payload);
    }).then(fn => {
      if (disposed) fn();
      else unlistenProgress = fn;
    }).catch(error => console.warn("Could not listen for rebuild progress:", error));

    // OS animation preference for scroll
    const mediaQuery = window.matchMedia('(prefers-reduced-motion: reduce)');
    const mapMotionToBehavior = (matches: boolean) => matches ? 'auto' : 'smooth';
    setScrollBehavior(mapMotionToBehavior(mediaQuery.matches));
    const mediaQueryScrollListener = (e: MediaQueryListEvent) => setScrollBehavior(mapMotionToBehavior(e.matches));
    mediaQuery.addEventListener('change', mediaQueryScrollListener);

    onCleanup(() => {
      disposed = true;
      unlisten?.();
      unlistenProgress?.();
      mediaQuery.removeEventListener('change', mediaQueryScrollListener);
    });
  });

  // Derived state
  const games = () => data()?.games ?? [];
  const toDownloadLater = () => data()?.toDownloadLater ?? new Set<string>();

  const availableGenres = createMemo(() => getAllGenres(games()));
  const repackSizeRange = createMemo(() => games().length ? getSizeRange(games(), 'repack') : DEFAULT_SIZE_RANGE);
  const originalSizeRange = createMemo(() => games().length ? getSizeRange(games(), 'original') : DEFAULT_SIZE_RANGE);
  const genreCounts = createMemo(() => getGenreCounts(games()));
  const visibleGenreChips = createMemo(() =>
    showAllGenres() ? genreCounts() : genreCounts().slice(0, GENRE_CHIP_LIMIT)
  );
  const filteredGames = createMemo(() => sortGames(filterGames(games(), filters()), sortMode()));
  const totalPages = createMemo(() => Math.ceil(filteredGames().length / itemsPerPage()));
  createEffect(() => {
    if (data.loading || !data()) return;
    const lastPage = Math.max(1, totalPages());
    if (currentPage() > lastPage) setCurrentPage(lastPage);
  });
  const paginatedGames = createMemo(() => {
    const start = (currentPage() - 1) * itemsPerPage();
    return filteredGames().slice(start, start + itemsPerPage());
  });

  const handleFilterChange = (newFilters: FilterState) => {
    setFilters(newFilters);
    setCurrentPage(1);
    scrollElement.scrollTo({ top: 0, behavior: "instant" });
  };

  // One tap picks a genre (tap again to clear); Ctrl/Shift-tap adds or removes it.
  const toggleGenreChip = (genre: string, additive: boolean) => {
    const current = filters().genres;
    let genres: string[];
    if (additive) {
      genres = current.includes(genre) ? current.filter(g => g !== genre) : [...current, genre];
    } else {
      genres = current.length === 1 && current[0] === genre ? [] : [genre];
    }
    handleFilterChange({ ...filters(), genres });
  };

  const handleSortChange = (value: SortMode) => {
    setSortMode(value);
    setCurrentPage(1);
    scrollElement.scrollTo({ top: 0, behavior: "instant" });
  };

  const handlePageChange = (page: number) => {
    setCurrentPage(page);
    scrollElement.scrollTo({ top: 0, behavior: scrollBehavior() });
  };

  return (
    <div class="h-full overflow-y-auto no-scrollbar" ref={element => {
      scrollElement = element;
      rememberScroll(element, () => "discovery");
    }}>
      <div>
        <Suspense fallback={<LoadingPage />}>
          {/* Sticky Header */}
          <div class="sticky top-0 z-50 px-4 pt-6 bg-background/95 backdrop-blur-sm pb-4 border-b border-secondary-20/20 shadow-lg">
            {/* Mode, sort and rebuild */}
            <div class="flex flex-wrap items-center gap-3 mb-4 px-1">
              <div class="flex rounded-lg border border-secondary-20/40 overflow-hidden" role="tablist" aria-label="Which games to show">
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode() === 'featured'}
                  class={`flex items-center gap-2 px-4 py-2 text-sm transition-colors ${mode() === 'featured' ? 'bg-accent text-background font-semibold' : 'text-muted hover:text-text hover:bg-secondary-20/30'}`}
                  onClick={() => switchMode('featured')}
                >
                  <Sparkles class="size-4" aria-hidden="true" /> Featured
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode() === 'all'}
                  class={`flex items-center gap-2 px-4 py-2 text-sm transition-colors ${mode() === 'all' ? 'bg-accent text-background font-semibold' : 'text-muted hover:text-text hover:bg-secondary-20/30'}`}
                  onClick={() => switchMode('all')}
                >
                  <LayoutGrid class="size-4" aria-hidden="true" /> All games
                </button>
              </div>

              <label class="flex items-center gap-2 text-sm text-muted">
                Sort by
                <span class="relative">
                  {/* appearance-none: WebKitGTK otherwise draws a white native box */}
                  <select
                    class="appearance-none rounded-lg border border-secondary-20/40 bg-background pl-3 pr-9 py-2 text-sm text-text focus:outline-none focus:border-accent cursor-pointer"
                    value={sortMode()}
                    onChange={e => handleSortChange(e.currentTarget.value as SortMode)}
                  >
                    <For each={SORT_OPTIONS}>
                      {opt => <option class="bg-background text-text" value={opt.value}>{opt.label}</option>}
                    </For>
                  </select>
                  <ChevronDown class="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 size-4 text-muted" aria-hidden="true" />
                </span>
              </label>

              <div class="ml-auto flex items-center gap-3">
                <Show when={rebuildStatus()}>
                  {status => <span class="text-sm text-muted" aria-live="polite">{status().message}</span>}
                </Show>
                <button
                  type="button"
                  class="flex items-center gap-2 rounded-lg border border-accent/60 px-4 py-2 text-sm text-accent hover:bg-accent/10 disabled:opacity-60 disabled:cursor-wait transition-colors"
                  onClick={rebuildIndex}
                  disabled={rebuilding()}
                  title="Re-download every game (with genres, sizes and covers) and rebuild search"
                >
                  <RefreshCw class={`size-4 ${rebuilding() ? 'animate-spin' : ''}`} aria-hidden="true" />
                  {rebuilding() ? 'Rebuilding...' : 'Rebuild index'}
                </button>
              </div>
            </div>

            <FilterBar
              availableGenres={availableGenres()}
              repackSizeRange={repackSizeRange()}
              originalSizeRange={originalSizeRange()}
              filters={filters()}
              onFilterChange={handleFilterChange}
              currentPage={currentPage()}
              totalPages={totalPages()}
              onPageChange={handlePageChange}
            />
            {/* One-tap genre chips */}
            <Show when={genreCounts().length > 0}>
              <div class="mt-3 flex flex-wrap gap-2 px-1" aria-label="Genres">
                <button
                  type="button"
                  class={`rounded-full px-3 py-1 text-xs border transition-colors ${filters().genres.length === 0 ? 'bg-accent text-background border-accent font-semibold' : 'border-secondary-20/40 text-muted hover:text-text hover:border-accent/60'}`}
                  onClick={() => handleFilterChange({ ...filters(), genres: [] })}
                >
                  All genres
                </button>
                <For each={visibleGenreChips()}>
                  {chip => (
                    <button
                      type="button"
                      aria-pressed={filters().genres.includes(chip.genre)}
                      class={`rounded-full px-3 py-1 text-xs border transition-colors ${filters().genres.includes(chip.genre) ? 'bg-accent text-background border-accent font-semibold' : 'border-secondary-20/40 text-muted hover:text-text hover:border-accent/60'}`}
                      onClick={e => toggleGenreChip(chip.genre, e.ctrlKey || e.shiftKey || e.metaKey)}
                      title="Tap to show only this genre. Ctrl/Shift-tap to combine genres."
                    >
                      {chip.genre} <span class="opacity-70">{chip.count}</span>
                    </button>
                  )}
                </For>
                <Show when={genreCounts().length > GENRE_CHIP_LIMIT}>
                  <button
                    type="button"
                    class="rounded-full px-3 py-1 text-xs text-accent hover:underline"
                    onClick={() => setShowAllGenres(v => !v)}
                  >
                    {showAllGenres() ? 'Fewer genres' : `+${genreCounts().length - GENRE_CHIP_LIMIT} more`}
                  </button>
                </Show>
              </div>
            </Show>

            <div class="mt-2 px-1 text-sm text-muted">
              Showing {paginatedGames().length} of {filteredGames().length} {mode() === 'all' ? 'games in the catalog' : 'featured games'}
              {filters().genres.length > 0 && ` (filtered)`}
            </div>
          </div>

          {/* Games Grid */}
          <div class="relative flex flex-col bg-linear-to-br from-background to-background-70 w-full grow overflow-y-auto no-scrollbar">
            <div class="flex flex-col gap-6 p-4 md:p-6 lg:p-8 max-w-480 mx-auto w-full">
              <For each={paginatedGames()}>
                {(game) => (
                  <LazyDiscoveryRow
                    game={game}
                    isFavorite={toDownloadLater().has(game.title)}
                  />
                )}
              </For>

              <Show when={paginatedGames().length === 0}>
                <div class="flex flex-col items-center justify-center py-20 text-muted">
                  <p>No games found matching your criteria</p>
                  <Show when={mode() === 'all' && games().length === 0}>
                    <p class="mt-2 text-sm">The catalog is empty. Press <span class="text-accent">Rebuild index</span> to download it.</p>
                  </Show>
                </div>
              </Show>
            </div>
          </div>
        </Suspense>
      </div>
    </div>
  );
}
