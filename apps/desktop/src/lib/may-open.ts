// What "Open" is offered for: only what is looked at, listened to or read. The backend
// holds to the same rules whatever the page says (src-tauri/src/may_open.rs, where they
// are explained, and whose test holds the two lists of kinds to each other); this greys
// the item out and says why.

/** The kinds of file that are opened. Lower case, no dot. */
export const PASSIVE = new Set([
  "3gp", "asf", "avi", "divx", "f4v", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg",
  "mts", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv", "aac", "ac3", "aif", "aiff", "alac",
  "ape", "cue", "dff", "dsf", "dts", "flac", "m3u", "m4a", "m4b", "mid", "midi", "mka", "mp3",
  "oga", "ogg", "opus", "wav", "wma", "wv", "avif", "bmp", "gif", "heic", "heif", "jpeg",
  "jpg", "png", "tif", "tiff", "webp", "ass", "idx", "smi", "srt", "ssa", "sub", "sup", "vtt",
  "azw3", "cb7", "cbr", "cbz", "djv", "djvu", "docx", "epub", "fb2", "log", "md", "md5",
  "mobi", "nfo", "odp", "ods", "odt", "pdf", "pptx", "rtf", "sfv", "sha1", "sha256", "txt",
  "xlsx", "7z", "bz2", "dmg", "gz", "iso", "rar", "tar", "tgz", "xz", "zip", "zst", "torrent",
]);

/** Whether the system reads this name as it is written: no dots or spaces at its end
    (Windows drops them), no colon (a stream of the file). */
const plain = (name: string) => name !== "" && !name.includes(":") && name.replace(/[.\s]+$/u, "") === name;

/** Whether a file or a folder of a torrent (its path, `/` between folders) is opened. */
export function mayOpen(path: string, folder: boolean): boolean {
  const parts = path.split("/");
  if (!parts.every(plain)) return false;
  const name = parts[parts.length - 1];
  const dot = name.lastIndexOf(".");
  const ext = dot > 0 ? name.slice(dot + 1) : null;
  // A folder only with no ending after a dot, or figures: macOS takes "Extras.app" for a
  // program, Windows "Extras.{21EC2020-...}" for what that number names.
  if (folder) return ext == null || /^[0-9]*$/.test(ext);
  return ext != null && PASSIVE.has(ext.toLowerCase());
}
