import { createPersistedWidth } from "./persistedWidth";

/** Split file-browser right tree width persisted to localStorage, in CSS pixels. */
export const DEFAULT_FILE_TREE_WIDTH = 220;
export const MIN_FILE_TREE_WIDTH = 160;
export const MAX_FILE_TREE_WIDTH = 360;
export const FILE_TREE_WIDTH_STORAGE_KEY = "yi-agent.fileTreeWidth";

const width = createPersistedWidth({
  storageKey: FILE_TREE_WIDTH_STORAGE_KEY,
  defaultPx: DEFAULT_FILE_TREE_WIDTH,
  minPx: MIN_FILE_TREE_WIDTH,
  maxPx: MAX_FILE_TREE_WIDTH,
});

export const clampFileTreeWidth = width.clamp;
export const loadFileTreeWidth = width.load;
export const saveFileTreeWidth = width.save;
