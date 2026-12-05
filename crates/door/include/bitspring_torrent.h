/*
 * bitspring_torrent.h: the C door into BitSpring Torrent's engine, for the native apps. Swift
 * imports it as the module TorrentFFI (module.modulemap beside it); the Windows app declares
 * the same four functions in C# (apps/windows/BitSpringTorrent/Core/Door.cs). The Rust half is
 * crates/door/src/door.rs. Written by hand: keep it in step with door.rs.
 *
 * The engine answers the commands the web interface called through Tauri, by the same names
 * and with the same answers (crates/door/src/commands.rs lists them and their arguments).
 *
 * Strings are NUL-terminated UTF-8 (paths: the file system's own bytes). A string the engine
 * returns is the caller's until it is given to bst_free; a string the caller passes is only
 * borrowed for the call. An error is a JSON string: "what went wrong".
 */
#ifndef BITSPRING_TORRENT_H
#define BITSPRING_TORRENT_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

#pragma clang assume_nonnull begin

/*
 * Start the engine: once per process. state_dir holds the settings, the list of torrents and
 * resume data (the Tauri app's was ~/Library/Application Support/dev.bitspring.torrent);
 * download_dir is where downloads go on a first start (NULL: a folder in state_dir).
 * Returns NULL when it started; otherwise the error, to be freed with bst_free.
 */
char *_Nullable bst_start(const char *state_dir, const char *_Nullable download_dir);

/*
 * Run a command with its arguments as one JSON object (NULL or "" for none). Returns the
 * answer or the error as JSON, never NULL, to be freed with bst_free; *ok is set to true for
 * an answer, false for an error. Blocks until the command is done, which may take long (a
 * magnet link's description, a move to another disk): never call it on the main thread. Any
 * number of threads may call it at once.
 */
char *bst_invoke(const char *command, const char *_Nullable args_json, bool *_Nullable ok);

/* Give back a string bst_start or bst_invoke returned. NULL does nothing. */
void bst_free(char *_Nullable json);

/* The process is ending: resume data is written, so the next start checks nothing again. */
void bst_shutdown(void);

#pragma clang assume_nonnull end

#ifdef __cplusplus
}
#endif

#endif /* BITSPRING_TORRENT_H */
