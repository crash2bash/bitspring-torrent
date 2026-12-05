# Two ways to a native Windows window

The main screen of the design (`apps/apple/design/canvas/project/Main.dc.html`), drawn twice
on the same frozen data (`demo.json`), to choose what the Windows app is built with:

- `WinUI/` — WinUI 3 in C#, as BitSpring Video's Windows app is: XAML, the system's controls
  (list, search box, combo box, buttons, the window's own caption buttons), in-app acrylic.
- `Rust/` — by hand in Rust: a Win32 window without a caption, Direct2D for shapes,
  DirectWrite for words. Every control is a picture plus a hit test written here; the
  window's buttons, hover and selection included.

Neither talks to the engine: they are pictures of one screen, meant to be compared, then
the loser removed.

`.github/workflows/windows-compare.yml` builds both on `windows-latest`, starts each twice,
photographs the window, and writes a table: the time from the process's start to the first
frame (each writes it with `--log FILE`), memory, threads, and the size of what ships.

The Rust one also builds here on the Mac:

    cd apps/windows/compare/Rust && cargo xwin build --release --target x86_64-pc-windows-msvc

The WinUI one does not: its XAML compiler runs only on Windows.

The cells of the rows' strips come from the canvas's own random sequence (mulberry32), written
the same way in both, so both draw the same strips.
