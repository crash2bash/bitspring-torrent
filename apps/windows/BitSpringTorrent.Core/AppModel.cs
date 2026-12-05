using System.Collections.ObjectModel;
using System.Text.Json.Nodes;

namespace BitSpringTorrent.Core;

/// <summary>What only the system can do, done by the window's side: show a place in Explorer,
/// start a player.</summary>
public interface IShell
{
    /// <summary>Shows <paramref name="path"/> (or the nearest folder of it that exists).</summary>
    void Reveal(string path);

    /// <summary>Starts BitSpring Video (or the player the settings name) on a stream.</summary>
    void Play(string address, string? player);
}

/// <summary>What the window shows and does: the list, the torrent in the inspector, the
/// session, the limits. Asks the engine for the list every second, and for the inspector's
/// torrent with it, as the Mac's AppModel.swift does. Lives on the window's thread: every
/// await comes back to it.</summary>
public sealed class AppModel : Observable
{
    public IBackend Backend { get; }
    public Strings S { get; }
    private readonly IShell shell;

    public AppModel(IBackend backend, Strings strings, IShell shell)
    {
        Backend = backend;
        S = strings;
        this.shell = shell;
        foreach (var f in Filters.All)
            FilterItems.Add(new FilterItem(f, strings.T(f == Filter.All ? "mac.all" : "filter." + f.Key())) { Chosen = f == Filter.All });
    }

    public Snapshot? Snapshot { get; private set; }
    public ObservableCollection<TorrentRow> Rows { get; } = [];
    public ObservableCollection<FilterItem> FilterItems { get; } = [];
    public ObservableCollection<string> Categories { get; } = [];
    public InspectorPanel Inspector { get; } = new();
    public SessionPanel Session { get; } = new();
    public Settings? Settings { get; private set; }

    private Filter filter = Filter.All;
    public Filter Filter
    {
        get => filter;
        set
        {
            if (!Set(ref filter, value)) return;
            foreach (var f in FilterItems) f.Chosen = f.Filter == value;
            Show();
        }
    }

    private string? category;
    /// <summary>The category the list is narrowed to; null for any.</summary>
    public string? Category { get => category; set { if (Set(ref category, value)) Show(); } }

    private string search = "";
    public string Search { get => search; set { if (Set(ref search, value ?? "")) Show(); } }

    /// <summary>The torrents picked in the list.</summary>
    public HashSet<string> Selection { get; private set; } = [];

    private string? focus;
    /// <summary>The torrent the inspector shows: the one last picked.</summary>
    public string? Focus
    {
        get => focus;
        set
        {
            if (!Set(ref focus, value)) return;
            details = null;
            ShowInspector();
            _ = LoadDetails();
        }
    }

    private TorrentDetails? details;

    private string? toast;
    /// <summary>One line about something that happened or went wrong; it goes by itself.</summary>
    public string? Toast { get => toast; private set { if (Set(ref toast, value)) Changed(nameof(HasToast)); } }
    public bool HasToast => Toast != null;

    private bool empty;
    /// <summary>No torrents at all: the list shows how to add one.</summary>
    public bool Empty { get => empty; private set => Set(ref empty, value); }

    private bool noMatch;
    /// <summary>Torrents there are, but none the filter, category and search let through.</summary>
    public bool NoMatch { get => noMatch; private set => Set(ref noMatch, value); }

    private readonly List<(ulong Down, ulong Up)> history = [];
    private CancellationTokenSource? polling, toastTimer;
    private int ticks;

    // --- Asking the engine ---------------------------------------------------------------

    public void Start()
    {
        if (polling != null) return;
        polling = new CancellationTokenSource();
        _ = Loop(polling.Token);
        _ = LoadSettings();
    }

    public void Stop() => polling?.Cancel();

    private async Task Loop(CancellationToken stop)
    {
        while (!stop.IsCancellationRequested)
        {
            await Refresh();
            try { await Task.Delay(1000, stop); }
            catch (TaskCanceledException) { break; }
        }
    }

    public async Task Refresh()
    {
        try
        {
            var snap = await Backend.Call<Snapshot>("snapshot");
            Snapshot = snap;
            history.Add((snap.Session.DownloadSpeed, snap.Session.UploadSpeed));
            if (history.Count > 60) history.RemoveRange(0, history.Count - 60);
            Session.Update(snap.Session, history, S);
            SyncCategories(snap);
            Show();
            // The first torrent, when nothing is picked yet, so the inspector is never empty
            // while there is something to show.
            if (focus == null || snap.Torrents.All(t => t.Id != focus))
            {
                var first = Visible().FirstOrDefault()?.Id;
                Selection = first != null ? [first] : [];
                Focus = first;
            }
        }
        catch (Exception e)
        {
            Say(e);
        }
        await LoadDetails();
        ticks++;
        if (ticks % 3 == 0)
        {
            try
            {
                var notices = await Backend.Call<List<Notice>>("take_notices");
                if (notices.LastOrDefault() is { } last) Say(last.Text(S));
            }
            catch (EngineError) { }
        }
    }

    private async Task LoadDetails()
    {
        if (focus is not { } id)
        {
            details = null;
            ShowInspector();
            return;
        }
        try
        {
            var d = await Backend.Call<TorrentDetails>("details", Wire.Args(("id", id)));
            if (d.Summary.Id == focus) details = d;
        }
        catch (EngineError) { }
        ShowInspector();
    }

    public async Task LoadSettings()
    {
        try
        {
            var view = await Backend.Call<SettingsView>("get_settings");
            Settings = view.Settings;
            RestartPending |= view.RestartPending;
            Changed(nameof(Settings));
        }
        catch (EngineError e) { Say(e); }
    }

    // --- The list ------------------------------------------------------------------------

    public IReadOnlyList<TorrentSummary> Torrents => Snapshot?.Torrents ?? [];

    /// <summary>The rows the list shows: of the filter, the category and the search, in the
    /// order added.</summary>
    public IEnumerable<TorrentSummary> Visible()
    {
        var words = Search.Split(' ', StringSplitOptions.RemoveEmptyEntries).Select(w => w.ToLowerInvariant()).ToArray();
        return Torrents.Where(t =>
            Filter.Matches(t)
            && (Category == null || t.Category == Category)
            && words.All(w => t.Name.Contains(w, StringComparison.OrdinalIgnoreCase)));
    }

    private void Show()
    {
        var visible = Visible().ToList();
        InspectorPanel.Sync(Rows, visible, t => t.Id, (r, t) => r.Id == t.Id, t => new TorrentRow(t.Id), (r, t) => r.Update(t, S));
        foreach (var f in FilterItems) f.Count = Torrents.Count(t => f.Filter.Matches(t));
        Empty = Torrents.Count == 0;
        NoMatch = !Empty && visible.Count == 0;
        ShowInspector();
    }

    private void ShowInspector()
    {
        if (Torrents.FirstOrDefault(t => t.Id == focus) is { } t) Inspector.Update(t, details, S);
        else Inspector.Clear();
    }

    private void SyncCategories(Snapshot snap)
    {
        if (Settings is { } st && !st.Categories.SequenceEqual(snap.Categories))
        {
            Settings = st with { Categories = snap.Categories };
            Changed(nameof(Settings));
        }
        var names = snap.Categories.Select(c => c.Name).ToList();
        if (Categories.SequenceEqual(names)) return;
        Categories.Clear();
        foreach (var n in names) Categories.Add(n);
    }

    public TorrentSummary? Focused => Torrents.FirstOrDefault(t => t.Id == focus);

    public List<string> Chosen => Selection.Count > 0 ? [.. Selection] : focus != null ? [focus] : [];

    /// <summary>The list's selection, as the list has it now.</summary>
    public void Picked(IEnumerable<string> ids, string? last)
    {
        Selection = [.. ids];
        if (last != null) Focus = last;
    }

    /// <summary>A torrent just added: shown, picked, in the inspector.</summary>
    public void Added(string id)
    {
        Filter = Filter.All;
        Picked([id], id);
        _ = Refresh();
    }

    // --- What can be done to torrents ----------------------------------------------------

    public void Pause(List<string> ids) => Run(() => Backend.Send("pause", Wire.Args(("ids", Wire.List(ids)))));
    public void Resume(List<string> ids) => Run(() => Backend.Send("resume", Wire.Args(("ids", Wire.List(ids)))));
    public void StartNow(List<string> ids) => Run(() => Backend.Send("start_now", Wire.Args(("ids", Wire.List(ids)))));
    public void Recheck(List<string> ids) => Run(() => Backend.Send("recheck", Wire.Args(("ids", Wire.List(ids)))));

    public void Remove(List<string> ids, bool deleteFiles) =>
        Run(() => Backend.Send("remove", Wire.Args(("ids", Wire.List(ids)), ("delete_files", deleteFiles))));

    public void SetPriority(List<string> ids, Priority p) =>
        Run(() => Backend.Send("set_priority", Wire.Args(("ids", Wire.List(ids)), ("priority", Wire.Node(p)))));

    public void SetInOrder(List<string> ids, bool on) =>
        Run(() => Backend.Send("set_in_order", Wire.Args(("ids", Wire.List(ids)), ("in_order", on))));

    public void SetCategory(List<string> ids, string? name) =>
        Run(() => Backend.Send("set_category", Wire.Args(("ids", Wire.List(ids)), ("category", name))));

    /// <summary>A file's priority, or (null) the file left out of the download.</summary>
    public void SetFile(string id, FileEntry file, Priority? priority)
    {
        if (details is not { } d || d.Summary.Id != id) return;
        Run(async () =>
        {
            if (priority is { } p)
            {
                if (!file.Included)
                {
                    var files = d.Files.Where(f => f.Included || f.Index == file.Index).Select(f => f.Index);
                    await Backend.Send("set_files", Wire.Args(("id", id), ("files", Wire.List(files))));
                }
                await Backend.Send("set_file_priority", Wire.Args(("id", id), ("files", Wire.List([file.Index])), ("priority", Wire.Node(p))));
            }
            else
            {
                var files = d.Files.Where(f => f.Included && f.Index != file.Index).Select(f => f.Index);
                await Backend.Send("set_files", Wire.Args(("id", id), ("files", Wire.List(files))));
            }
        });
    }

    /// <summary>A torrent's own speed limits, bytes per second; null for none.</summary>
    public void SetTorrentLimits(string id, uint? download, uint? upload) =>
        Run(() => Backend.Send("set_torrent_limits", Wire.Args(("id", id), ("download", download), ("upload", upload))));

    /// <summary>For how long torrents that have everything go on giving it.</summary>
    public void SetSeeding(List<string> ids, SeedRule rule) =>
        Run(() => Backend.Send("set_seeding", Wire.Args(("ids", Wire.List(ids)), ("rule", Wire.Node(rule)))));

    /// <summary>Moves a torrent's files into a folder, as the web interface does: files of its
    /// names found there are taken only when <paramref name="take"/> says so (a person knows
    /// whether they are its own); what came of it is said.</summary>
    public async Task Move(string id, string folder, Func<int, string, Task<bool>> take)
    {
        var name = Torrents.FirstOrDefault(t => t.Id == id)?.Name ?? id;
        try
        {
            // The row says "moving" as soon as the move has begun.
            _ = Task.Delay(250).ContinueWith(_ => Refresh(), Here()).Unwrap();
            var m = await Backend.Call<MoveOutcome>("move_files", Wire.Args(("id", id), ("folder", folder)));
            if (!m.Moved && m.FoundFiles > 0)
            {
                if (!await take(m.FoundFiles, m.Folder)) return;
                m = await Backend.Call<MoveOutcome>("move_files", Wire.Args(("id", id), ("folder", folder), ("take_found", true)));
            }
            if (m.NoRoom is { } room) Say(S.T("move.noRoom", ("name", name), ("folder", m.Folder), ("need", Format.Size(room.Need, S)), ("free", Format.Size(room.Free, S))));
            else if (m.ShortBy is { } shortBy) Say(S.T("move.short", ("name", name), ("folder", m.Folder), ("short", Format.Size(shortBy, S))));
            else if (m.FoundFiles > 0) Say(S.T("move.found", ("name", name), ("folder", m.Folder)));
            else if (m.LeftBehind > 0) Say(S.Plural("move.leftBehind", m.LeftBehind, ("name", name)));
            else if (m.MovedFiles > 0) Say(S.T("move.done", ("name", name), ("folder", m.Folder)));
            else Say(S.T("move.already", ("name", name)));
        }
        catch (EngineError e)
        {
            Say(S.T("move.failed", ("name", name), ("why", e.Message)));
        }
        finally
        {
            await Refresh();
        }
    }

    // --- Limits --------------------------------------------------------------------------

    public void SetAltLimits(bool second) => Run(() => Backend.Send("set_alt_limits", Wire.Args(("second", second))));

    /// <summary>The settings with a change made: the limits of a set, the schedule, ...</summary>
    public void Change(Func<Settings, Settings> edit)
    {
        if (Settings is not { } s) return;
        var changed = edit(s);
        Settings = changed;
        Changed(nameof(Settings));
        Run(async () =>
        {
            if (await Backend.Call<bool>("update_settings", Wire.Args(("settings", Wire.Node(changed))))) RestartPending = true;
        });
    }

    private bool restartPending;
    /// <summary>Changes saved that hold only once the app is started again (the network's).</summary>
    public bool RestartPending { get => restartPending; private set => Set(ref restartPending, value); }

    /// <summary>A category made, or its folder changed (null: with the other downloads).</summary>
    public void SaveCategory(string name, string? folder) =>
        Run(() => Backend.Send("save_category", Wire.Args(("name", name), ("folder", folder))));

    public void RenameCategory(string from, string to) =>
        Run(() => Backend.Send("rename_category", Wire.Args(("from", from), ("to", to))));

    public void RemoveCategory(string name) =>
        Run(() => Backend.Send("remove_category", Wire.Args(("name", name))));

    /// <summary>The recent folders forgotten: one, or all (null).</summary>
    public void ForgetFolders(string? folder) =>
        Run(async () =>
        {
            await Backend.Send("forget_folders", Wire.Args(("folder", folder)));
            await LoadSettings();
        });

    // --- Files and players ---------------------------------------------------------------

    public void Reveal(string id, string path = "") => _ = Do(async () =>
    {
        var place = await Backend.Call<string>("place_of", Wire.Args(("id", id), ("path", path)));
        shell.Reveal(place);
    });

    /// <summary>Starts BitSpring Video (or the player the settings name) on a file while it
    /// downloads.</summary>
    public void Play(string id, int file) => _ = Do(async () =>
    {
        await Backend.Send("start_now", Wire.Args(("ids", Wire.List([id]))));
        var address = await Backend.Call<string>("stream_url", Wire.Args(("id", id), ("file", file)));
        shell.Play(address, Settings?.VideoPlayer);
    });

    /// <summary>What the system handed the app (its arguments, a second start's), read by the
    /// engine as it reads a stranger's link.</summary>
    public async Task<List<Source>> Incoming(IEnumerable<string> items, string? folder)
    {
        try
        {
            return await Backend.Call<List<Source>>("incoming", Wire.Args(("items", Wire.List(items)), ("folder", folder)));
        }
        catch (EngineError e)
        {
            Say(e);
            return [];
        }
    }

    // --- Words for the user ----------------------------------------------------------------

    public void Say(string text)
    {
        Toast = text;
        toastTimer?.Cancel();
        toastTimer = new CancellationTokenSource();
        var mine = toastTimer.Token;
        _ = Task.Delay(5000, mine).ContinueWith(_ => { if (!mine.IsCancellationRequested) Toast = null; }, Here());
    }

    public void Say(Exception e) => Say(e.Message);

    /// <summary>The window's thread where there is one (WinUI), the pool in tests.</summary>
    private static TaskScheduler Here() =>
        SynchronizationContext.Current != null ? TaskScheduler.FromCurrentSynchronizationContext() : TaskScheduler.Default;

    private async Task Do(Func<Task> work)
    {
        try { await work(); }
        catch (Exception e) { Say(e); }
    }

    private void Run(Func<Task> work) => _ = Do(async () =>
    {
        await work();
        await Refresh();
    });
}

