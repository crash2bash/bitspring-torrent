// A torrent's files as the folders they are in: a tree, shown row by row with the folders
// that are open. A torrent of a hundred tracks in a dozen albums is a dozen rows to start
// with, not a hundred.

export interface Leaf {
  index: number;
  /** Folders and name, joined with "/". */
  path: string;
  length: number;
}

export interface Folder<F extends Leaf> {
  /** What is shown: its name, or the names of folders that hold nothing but the next one,
      joined ("Album/CD1"), so that a chain of them is one row. */
  name: string;
  /** From the torrent's top: what says whether it is open. Empty for the top itself. */
  path: string;
  folders: Folder<F>[];
  files: F[];
  /** Every file under it, however deep. */
  all: F[];
  length: number;
}

export type Row<F extends Leaf> =
  | { kind: "folder"; folder: Folder<F>; depth: number; open: boolean }
  | { kind: "file"; file: F; name: string; depth: number };

/** Numbers in names in their order: "2 - …" before "10 - …". */
const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }).compare;

/** The last part of a path: a file's own name. */
export const nameOf = (path: string) => path.slice(path.lastIndexOf("/") + 1);

export function buildTree<F extends Leaf>(files: F[]): Folder<F> {
  const root: Folder<F> = { name: "", path: "", folders: [], files: [], all: [], length: 0 };
  const made = new Map<string, Folder<F>>([["", root]]);
  for (const file of files) {
    const parts = file.path.split("/");
    let here = root;
    let path = "";
    for (const part of parts.slice(0, -1)) {
      path = path ? `${path}/${part}` : part;
      let next = made.get(path);
      if (!next) {
        next = { name: part, path, folders: [], files: [], all: [], length: 0 };
        made.set(path, next);
        here.folders.push(next);
      }
      here = next;
    }
    here.files.push(file);
  }
  return finish(root);
}

/** Sorts, adds up, and makes chains of folders one row, from the bottom up. */
function finish<F extends Leaf>(folder: Folder<F>): Folder<F> {
  folder.folders = folder.folders.map((f) => {
    let one = finish(f);
    // A folder with nothing in it but one folder is shown as one row with it.
    while (one.files.length === 0 && one.folders.length === 1) {
      const inner = one.folders[0];
      one = { ...inner, name: `${one.name}/${inner.name}` };
    }
    return one;
  });
  folder.folders.sort((a, b) => byName(a.name, b.name));
  folder.files.sort((a, b) => byName(nameOf(a.path), nameOf(b.path)));
  folder.all = [...folder.folders.flatMap((f) => f.all), ...folder.files];
  folder.length = folder.all.reduce((sum, f) => sum + f.length, 0);
  return folder;
}

/** Lower case, accents dropped, so "beyonce" finds "Beyoncé". */
const fold = (s: string) => s.toLowerCase().normalize("NFKD").replace(/[̀-ͯ]/g, "");

/** The files whose path has every word in `find`, or null when nothing is looked for. */
export function matching<F extends Leaf>(root: Folder<F>, find: string): Set<F> | null {
  const words = fold(find).split(/\s+/).filter(Boolean);
  return words.length ? new Set(root.all.filter((f) => words.every((w) => fold(f.path).includes(w)))) : null;
}

/** The rows to show: the open folders' insides. Of the files found (`matches`), when
    something is looked for: only those, and the folders they are in, all open. */
export function rowsOf<F extends Leaf>(root: Folder<F>, open: ReadonlySet<string>, matches: Set<F> | null = null): Row<F>[] {
  const rows: Row<F>[] = [];
  const walk = (folder: Folder<F>, depth: number) => {
    for (const f of folder.folders) {
      if (matches && !f.all.some((file) => matches.has(file))) continue;
      const isOpen = matches != null || open.has(f.path);
      rows.push({ kind: "folder", folder: f, depth, open: isOpen });
      if (isOpen) walk(f, depth + 1);
    }
    for (const file of folder.files) {
      if (!matches || matches.has(file)) rows.push({ kind: "file", file, name: nameOf(file.path), depth });
    }
  };
  walk(root, 0);
  return rows;
}

/** The folders open at first: level by level from the top, each level opened whole while
    the rows shown stay within `most`. A torrent of a few files shows them all; a
    discography shows its albums, closed. */
export function openAtFirst<F extends Leaf>(root: Folder<F>, most = 24): Set<string> {
  const open = new Set<string>();
  let shown = root.folders.length + root.files.length;
  let level = root.folders;
  while (level.length > 0) {
    const more = level.reduce((sum, f) => sum + f.folders.length + f.files.length, 0);
    if (shown + more > most) break;
    for (const f of level) open.add(f.path);
    shown += more;
    level = level.flatMap((f) => f.folders);
  }
  return open;
}

/** Every folder under `folder`, itself among them: what a click with ⌥ opens or closes. */
export function foldersUnder<F extends Leaf>(folder: Folder<F>): string[] {
  return [folder.path, ...folder.folders.flatMap(foldersUnder)];
}

/** Whether all of these files are among those chosen, some of them, or none. */
export function chosenOf<F extends Leaf>(files: F[], chosen: (file: F) => boolean): "all" | "some" | "none" {
  let n = 0;
  for (const f of files) if (chosen(f)) n++;
  return n === 0 ? "none" : n === files.length ? "all" : "some";
}
