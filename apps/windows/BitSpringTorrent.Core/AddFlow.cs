using System.Collections.ObjectModel;

namespace BitSpringTorrent.Core;

/// <summary>Where the add dialog is.</summary>
public enum AddStage
{
    /// <summary>Nothing given yet: a link is typed or a file chosen.</summary>
    Typing,
    /// <summary>The engine is asking peers what is in the torrent.</summary>
    Looking,
    Ready,
    Adding,
    Failed,
}

/// <summary>A line of the add dialog's tree: a folder of the torrent, or a file in it.</summary>
public sealed class FileNode : Observable
{
    public string Name { get; init; } = "";
    public int Depth { get; init; }
    public bool IsFolder { get; init; }
    /// <summary>The file's index; -1 for a folder.</summary>
    public int Index { get; init; } = -1;
    public ulong Bytes { get; set; }
    public string Size { get; set; } = "";
    public bool Video { get; init; }
    /// <summary>"5 items" beside a folder's name.</summary>
    public string Note { get; set; } = "";
    public FileNode? Parent { get; init; }
    public List<FileNode> Children { get; } = [];

    private bool? chosen = true;
    /// <summary>A file: in or out. A folder: all in, all out, or null for some.</summary>
    public bool? Chosen { get => chosen; set { if (Set(ref chosen, value)) Changed(nameof(Skipped)); } }
    public bool Skipped => Chosen == false;

    private bool open = true;
    public bool Open { get => open; set { if (Set(ref open, value)) Changed(nameof(Glyph)); } }
    public string Glyph => IsFolder ? (Open ? "" : "") : "";

    private Priority priority = Priority.Normal;
    public Priority Priority { get => priority; set { if (Set(ref priority, value)) Changed(nameof(Level)); } }
    /// <summary>Lit cells: 0 out, 1 low or normal, 3 high.</summary>
    public int Level => IsFolder ? 0 : Chosen == false ? 0 : Priority == Priority.High ? 3 : 1;

    public double Indent => Depth * 20;

    public IEnumerable<FileNode> Files() => IsFolder ? Children.SelectMany(c => c.Files()) : [this];
}

/// <summary>The add dialog's work, as the Mac's AddFlow.swift: a link or a file is looked at
/// (the engine asks peers what is in it), files are chosen, a folder and a category, and the
/// torrent is added.</summary>
public sealed class AddFlow : Observable
{
    private readonly AppModel model;
    private Source? source;

    public AddFlow(AppModel model, Source? source = null)
    {
        this.model = model;
        this.source = source;
        category = model.Category;
        if (source != null) stage = AddStage.Looking;
    }

    private Strings S => model.S;

    /// <summary>It was added (a feed's entry then knows it was).</summary>
    public event Action? Done;

    private AddStage stage = AddStage.Typing;
    public AddStage Stage
    {
        get => stage;
        private set
        {
            if (!Set(ref stage, value)) return;
            foreach (var p in new[] { nameof(Typing), nameof(Looking), nameof(Ready), nameof(Failed), nameof(CanAdd), nameof(CanContinue) }) Changed(p);
        }
    }
    public bool Typing => Stage == AddStage.Typing;
    public bool Looking => Stage == AddStage.Looking;
    public bool Ready => Stage is AddStage.Ready or AddStage.Adding;
    public bool Failed => Stage == AddStage.Failed;

    private string link = "";
    public string Link { get => link; set { if (Set(ref link, value ?? "")) Changed(nameof(CanContinue)); } }
    public bool CanContinue => Typing && Link.Trim().Length > 0;

    private string error = "";
    public string Error { get => error; private set => Set(ref error, value); }

    public Preview? Preview { get; private set; }
    public string Title => Preview?.Name ?? S.T("add.title");
    public string From => source?.Kind == "path" ? S.T("mac.fromFile") : S.T("mac.fromLink");

    /// <summary>The tree, flattened to the lines that show (a closed folder hides its own).</summary>
    public ObservableCollection<FileNode> Lines { get; } = [];
    private readonly List<FileNode> roots = [];

    private string? folder;
    /// <summary>The folder to save into; null for the one the engine would choose.</summary>
    public string? Folder
    {
        get => folder;
        set
        {
            if (!Set(ref folder, value)) return;
            Changed(nameof(ShownFolder));
            // Taking the files found in one folder says nothing of another's: asked anew, and
            // the old folder's count (and its box) gone until the new one's answer.
            OverExisting = false;
            existing = [];
            Changed(nameof(Existing));
            Changed(nameof(HasExisting));
            Sums();
            _ = LookForExisting();
        }
    }
    public string ShownFolder => Folder ?? Preview?.OutputFolder ?? "";

    private string? category;
    /// <summary>The category; one with a folder of its own is where its torrents are saved,
    /// as the engine would save it without a folder given (the web interface's pickCategory).</summary>
    public string? Category
    {
        get => category;
        set
        {
            if (Set(ref category, value)) UseCategoryFolder();
        }
    }

    private void UseCategoryFolder()
    {
        if (Preview != null && model.FolderOf(category) is { } own) Folder = own;
    }

    private bool inOrder, startNow = true, overExisting;
    public bool InOrder { get => inOrder; set => Set(ref inOrder, value); }
    public bool StartNow { get => startNow; set => Set(ref startNow, value); }
    public bool OverExisting { get => overExisting; set { if (Set(ref overExisting, value)) Changed(nameof(CanAdd)); } }

    private List<int> existing = [];
    /// <summary>"2 files of these names are already in this folder."</summary>
    public string Existing => existing.Count > 0 ? S.Plural("add.existing", existing.Count) : "";
    public bool HasExisting => existing.Count > 0;

    private string chosenText = "", free = "", freeAfter = "";
    public string ChosenText { get => chosenText; private set => Set(ref chosenText, value); }
    public string Free { get => free; private set => Set(ref free, value); }
    /// <summary>"After adding, 1.2 TiB stays free on this disk", or that there is not room.</summary>
    public string FreeAfter { get => freeAfter; private set => Set(ref freeAfter, value); }
    private bool short_;
    public bool Short { get => short_; private set => Set(ref short_, value); }

    public ulong ChosenBytes => roots.SelectMany(r => r.Files()).Where(f => f.Chosen == true).Aggregate(0UL, (a, f) => a + f.Bytes);

    public bool CanAdd => Stage == AddStage.Ready && !checking && ChosenBytes > 0 && (existing.Count == 0 || OverExisting);

    /// <summary>Has a film to watch while it arrives.</summary>
    public bool CanWatch => Film is not null;

    /// <summary>The file "Add and watch" starts the player on, by the engine's own choice
    /// (media::pick_playable_file) among the files chosen: the first video in reading order,
    /// or else the first audio file.</summary>
    public int? Film
    {
        get
        {
            if (Preview is not { } p) return null;
            var chosen = roots.SelectMany(r => r.Files()).Where(f => f.Chosen == true).Select(f => f.Index).ToHashSet();
            int? First(MediaKind kind) => p.Files
                .Where(f => chosen.Contains(f.Index) && f.Kind == kind)
                .OrderBy(f => f.Path, ReadingOrder.Instance).ThenBy(f => f.Index)
                .Select(f => (int?)f.Index).FirstOrDefault();
            return First(MediaKind.Video) ?? First(MediaKind.Audio);
        }
    }

    /// <summary>The folders this machine has saved into lately, for the folder's menu.</summary>
    public IReadOnlyList<string> Recent => model.Settings?.RecentFolders ?? [];

    // --- Looking --------------------------------------------------------------------------

    /// <summary>Looks at what was typed.</summary>
    public Task LookAtLink()
    {
        var typed = Link.Trim();
        if (typed.Length == 0) return Task.CompletedTask;
        source = Source.Link(typed);
        return Look();
    }

    public Task LookAtFile(string path)
    {
        source = Source.FilePath(path);
        return Look();
    }

    public async Task Look()
    {
        if (source == null) return;
        Stage = AddStage.Looking;
        try
        {
            var p = await model.Backend.Call<Preview>("preview", Wire.Args(("source", Wire.Node(source))));
            Preview = p;
            BuildTree(p);
            existing = p.ExistingFiles;
            // A torrent looked at anew (after a failure, another link) is asked about afresh,
            // in the folder it would go to.
            OverExisting = false;
            if (Folder != null) await LookForExisting();
            // What is to be watched comes in order, from its first minute on.
            InOrder = p.PlayFile != null && p.Files.Any(f => f.Kind == MediaKind.Video);
            foreach (var n in new[] { nameof(Title), nameof(From), nameof(ShownFolder), nameof(Existing), nameof(HasExisting), nameof(CanWatch) }) Changed(n);
            Sums();
            Stage = AddStage.Ready;
            UseCategoryFolder();
        }
        catch (EngineError e)
        {
            Error = e.Message;
            Stage = AddStage.Failed;
        }
    }

    /// <summary>Back from a failure to typing a link again.</summary>
    public void Retry()
    {
        Preview = null;
        roots.Clear();
        Lines.Clear();
        Stage = AddStage.Typing;
    }

    private bool checking;
    private int checks;

    /// <summary>The files of the torrent's names in the folder now chosen. Add waits for the
    /// answer, and only the answer for the latest folder counts.</summary>
    private async Task LookForExisting()
    {
        if (Preview is not { } p) return;
        var check = ++checks;
        checking = true;
        Changed(nameof(CanAdd));
        List<int> found;
        try
        {
            found = await model.Backend.Call<List<int>>("existing_files", Wire.Args(("id", p.Id), ("folder", Folder)));
        }
        catch (EngineError) { found = []; }
        if (check != checks) return;
        existing = found;
        checking = false;
        // Consent is given to the files of this answer, after it is shown.
        OverExisting = false;
        Changed(nameof(Existing));
        Changed(nameof(HasExisting));
        Changed(nameof(CanAdd));
    }

    // --- The tree -------------------------------------------------------------------------

    private void BuildTree(Preview p)
    {
        roots.Clear();
        foreach (var f in p.Files.OrderBy(f => f.Index))
        {
            var parts = f.Path.Split('/', StringSplitOptions.RemoveEmptyEntries);
            var level = roots;
            FileNode? parent = null;
            for (var i = 0; i < parts.Length - 1; i++)
            {
                var dir = level.FirstOrDefault(n => n.IsFolder && n.Name == parts[i]);
                if (dir == null)
                {
                    dir = new FileNode { Name = parts[i], Depth = i, IsFolder = true, Parent = parent };
                    level.Add(dir);
                }
                parent = dir;
                level = dir.Children;
            }
            level.Add(new FileNode
            {
                Name = parts.Length > 0 ? parts[^1] : f.Path, Depth = parts.Length - 1, Index = f.Index, Parent = parent,
                Bytes = f.Length, Size = Format.Size(f.Length, S), Video = f.Kind == MediaKind.Video,
                Chosen = f.Included, Priority = f.Priority,
            });
        }
        foreach (var dir in roots.SelectMany(Folders))
        {
            dir.Bytes = dir.Files().Aggregate(0UL, (a, f) => a + f.Bytes);
            dir.Size = Format.Size(dir.Bytes, S);
            dir.Note = S.Plural("mac.items", dir.Files().Count());
            FixFolder(dir);
        }
        Flatten();
    }

    private static IEnumerable<FileNode> Folders(FileNode n) =>
        n.IsFolder ? n.Children.SelectMany(Folders).Append(n) : [];

    private void Flatten()
    {
        var lines = new List<FileNode>();
        void Walk(IEnumerable<FileNode> nodes)
        {
            foreach (var n in nodes)
            {
                lines.Add(n);
                if (n.IsFolder && n.Open) Walk(n.Children);
            }
        }
        Walk(roots);
        Lines.Clear();
        foreach (var l in lines) Lines.Add(l);
    }

    /// <summary>A folder opened or closed.</summary>
    public void Toggle(FileNode folder)
    {
        if (!folder.IsFolder) return;
        folder.Open = !folder.Open;
        Flatten();
    }

    /// <summary>A line's box clicked: a file in or out, a folder all in or all out.</summary>
    public void Choose(FileNode node, bool on)
    {
        foreach (var f in node.Files()) f.Chosen = on;
        // Every folder under it is all in or all out with it.
        foreach (var dir in Folders(node)) dir.Chosen = on;
        for (var p = node.Parent; p != null; p = p.Parent) FixFolder(p);
        Sums();
        Changed(nameof(CanWatch));
    }

    public void SetPriority(FileNode file, Priority p)
    {
        if (file.IsFolder)
        {
            foreach (var f in file.Files()) f.Priority = p;
            return;
        }
        file.Priority = p;
        if (file.Chosen == false) Choose(file, true);
    }

    private static void FixFolder(FileNode dir)
    {
        var files = dir.Files().ToList();
        dir.Chosen = files.All(f => f.Chosen == true) ? true : files.All(f => f.Chosen == false) ? false : null;
    }

    private void Sums()
    {
        if (Preview is not { } p) return;
        var chosen = ChosenBytes;
        ChosenText = S.T("mac.chosen", ("chosen", Format.Size(chosen, S)), ("total", Format.Size(p.TotalBytes, S)));
        var room = FreeSpace(ShownFolder);
        Free = room is { } r ? S.T("mac.free", ("free", Format.Size(r, S))) : "";
        Short = room is { } r2 && r2 < chosen;
        FreeAfter = room is not { } r3 ? "" : Short ? S.T("mac.notEnough", ("free", Format.Size(r3, S))) : S.T("mac.freeAfter", ("free", Format.Size(r3 - chosen, S)));
        Changed(nameof(CanAdd));
    }

    /// <summary>What is free on the disk a folder is on (or would be on: the nearest folder of
    /// it that is there).</summary>
    public static ulong? FreeSpace(string folder)
    {
        try
        {
            var dir = folder;
            while (dir.Length > 0 && !Directory.Exists(dir)) dir = System.IO.Path.GetDirectoryName(dir) ?? "";
            if (dir.Length == 0) return null;
            return (ulong)new DriveInfo(System.IO.Path.GetPathRoot(System.IO.Path.GetFullPath(dir))!).AvailableFreeSpace;
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    // --- Adding ---------------------------------------------------------------------------

    /// <summary>Adds it; <paramref name="watch"/>: and starts the player on its film as soon as
    /// it is in. False when it could not be added (Error says why).</summary>
    public async Task<bool> Commit(bool watch = false)
    {
        if (Preview is not { } p || !CanAdd) return false;
        var film = watch ? Film : null;
        Stage = AddStage.Adding;
        var files = roots.SelectMany(r => r.Files()).ToList();
        var chosen = files.Where(f => f.Chosen == true).Select(f => f.Index).OrderBy(i => i).ToList();
        var options = new AddOptions
        {
            Folder = Folder,
            // With nothing said of the files the engine leaves out those nobody asks for by
            // their names (the settings' list); such a one ticked here is said by name.
            OnlyFiles = chosen.Count == p.Files.Count && p.Files.All(f => f.Included) ? null : chosen,
            Paused = !StartNow && !watch,
            OverExisting = OverExisting,
            InOrder = InOrder || watch,
            Category = Category,
        };
        try
        {
            var outcome = await model.Backend.Call<AddOutcome>("add", Wire.Args(("source", Wire.Node(Source.Previewed(p.Id))), ("options", Wire.Node(options))));
            foreach (var priority in new[] { Priority.High, Priority.Low })
            {
                var raised = files.Where(f => f.Chosen == true && f.Priority == priority).Select(f => f.Index).ToList();
                if (raised.Count == 0) continue;
                try { await model.Backend.Send("set_file_priority", Wire.Args(("id", outcome.Id), ("files", Wire.List(raised)), ("priority", Wire.Node(priority)))); }
                catch (EngineError) { }
            }
            await model.Added(outcome.Id);
            Done?.Invoke();
            if (outcome.AlreadyPresent) model.Say(S.T("mac.already", ("name", p.Name)));
            if (watch && film is { } f) model.Play(outcome.Id, f);
            return true;
        }
        catch (EngineError e)
        {
            Error = e.Message;
            Stage = AddStage.Failed;
            return false;
        }
    }

    /// <summary>The dialog closed without adding: the engine lets go of what it was looking at.</summary>
    public void Cancel() => _ = model.Backend.Send("cancel_pending").ContinueWith(_ => { });
}

/// <summary>The engine's reading order of a torrent's paths (media::reading_order): folder by
/// folder, a folder's own files before its subfolders, names without regard to case and with
/// their numbers as numbers (E2 before E10).</summary>
public sealed class ReadingOrder : IComparer<string>
{
    public static readonly ReadingOrder Instance = new();

    public int Compare(string? a, string? b)
    {
        var x = (a ?? "").Split('/');
        var y = (b ?? "").Split('/');
        for (var i = 0; ; i++)
        {
            if (i >= x.Length || i >= y.Length) return (i < x.Length).CompareTo(i < y.Length);
            // A name with more of the path after it is a folder.
            var byKind = (i + 1 < x.Length).CompareTo(i + 1 < y.Length);
            if (byKind != 0) return byKind;
            var order = string.Compare(x[i], y[i], System.Globalization.CultureInfo.InvariantCulture,
                System.Globalization.CompareOptions.IgnoreCase | System.Globalization.CompareOptions.NumericOrdering);
            if (order != 0) return order;
        }
    }
}
