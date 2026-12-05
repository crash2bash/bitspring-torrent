namespace BitSpringTorrent.Core;

/// <summary>Making a torrent of a file or a folder, as the web interface's CreateDialog: what
/// of (measured before anything is read), its pieces, trackers, web seeds, a comment, private
/// with its source, seeded at once; then every byte read and hashed, which takes as long as the
/// disk does, how far it has got shown, and it can be called off.</summary>
public sealed class CreateFlow(AppModel model) : Observable
{
    private Strings S => model.S;

    /// <summary>Piece lengths to choose from: powers of two, 32 KiB to 16 MiB.</summary>
    public static readonly uint[] Lengths = [.. Enumerable.Range(0, 10).Select(i => 32u * 1024 << i)];

    private string path = "", measuredText = "", error = "", progressText = "";
    private SourceMeasure? measured;
    private uint? pieceLength;
    private bool making, seed = true, isPrivate;
    private double progress;

    public string Path { get => path; private set => Set(ref path, value); }
    public SourceMeasure? Measured { get => measured; private set { if (Set(ref measured, value)) { Changed(nameof(CanMake)); Changed(nameof(Pieces)); } } }
    /// <summary>"“Sintel”, 1.1 GiB, 11 files, 1 128 pieces".</summary>
    public string MeasuredText { get => measuredText; private set => Set(ref measuredText, value); }
    public string Error { get => error; private set { if (Set(ref error, value)) Changed(nameof(HasError)); } }
    public bool HasError => Error.Length > 0;
    public uint? PieceLength { get => pieceLength; set { if (Set(ref pieceLength, value)) { Changed(nameof(Pieces)); Describe(); } } }
    public string Trackers { get; set; } = "";
    public string WebSeeds { get; set; } = "";
    public string Comment { get; set; } = "";
    public string Source { get; set; } = "";
    public bool Private { get => isPrivate; set => Set(ref isPrivate, value); }
    public bool Seed { get => seed; set { if (Set(ref seed, value)) Changed(nameof(CanMake)); } }
    public bool Making { get => making; private set { if (Set(ref making, value)) Changed(nameof(CanMake)); } }
    /// <summary>0..1 of the bytes read.</summary>
    public double Progress { get => progress; private set => Set(ref progress, value); }
    public string ProgressText { get => progressText; private set => Set(ref progressText, value); }

    public uint Pieces => Measured is { } m && (PieceLength ?? m.PieceLength) is var l and > 0 ? (uint)((m.TotalBytes + l - 1) / l) : 0;

    /// <summary>Made into the list (seeded) needs Seed; saved as a file does not.</summary>
    public bool CanMake => Measured != null && !Making;

    /// <summary>Looks at what is at the path: its name, its size, how many files.</summary>
    public async Task Measure(string at)
    {
        // Only the answer about the path chosen last counts: a big folder measured slowly
        // never describes, or gets made in place of, the one picked after it.
        var measuring = ++measures;
        Path = at.Trim();
        Measured = null;
        MeasuredText = "";
        Error = "";
        if (Path.Length == 0) return;
        try
        {
            var m = await model.Backend.Call<SourceMeasure>("measure_source", Wire.Args(("path", Path)));
            if (measuring != measures) return;
            Measured = m;
            Describe();
        }
        catch (EngineError e) when (measuring == measures) { Error = e.Message; }
        catch (EngineError) { }
    }

    private int measures;

    private void Describe()
    {
        if (Measured is not { } m) return;
        MeasuredText = $"{S.T("create.measured", ("name", m.Name), ("size", Format.Size(m.TotalBytes, S)))}, {S.Plural("create.files", m.Files)}, {S.Plural("create.pieces", (int)Pieces)}";
    }

    /// <summary>Reads and hashes it all; <paramref name="saveTo"/> the .torrent file to write,
    /// null for none. What was made, or null (and why, in Error).</summary>
    public async Task<CreatedTorrent?> Make(string? saveTo)
    {
        if (Measured is not { } m || Making) return null;
        if (saveTo == null && !Seed) return null;
        Error = "";
        Making = true;
        Progress = 0;
        using var stop = new CancellationTokenSource();
        _ = Watch(m.TotalBytes, stop.Token);
        try
        {
            static List<string> Lines(string text) => [text];
            var made = await model.Backend.Call<CreatedTorrent>("create_torrent", Wire.Args(("new", Wire.Node(new NewTorrent
            {
                Path = Path,
                PieceLength = PieceLength,
                Private = Private,
                Trackers = Lines(Trackers),
                WebSeeds = Lines(WebSeeds),
                Comment = Comment.Trim() is { Length: > 0 } c ? c : null,
                Source = Private && Source.Trim() is { Length: > 0 } src ? src : null,
                SaveTo = saveTo,
                Seed = Seed,
            }))));
            model.Say(made.Seeding
                ? S.Plural("create.doneSeeding", (int)made.Pieces, ("name", made.Name))
                : S.Plural("create.done", (int)made.Pieces, ("name", made.Name)));
            if (made.Seeding) await model.Added(made.Id);
            return made;
        }
        catch (EngineError e)
        {
            Error = e.Message;
            return null;
        }
        finally
        {
            stop.Cancel();
            Making = false;
        }
    }

    private async Task Watch(ulong total, CancellationToken stop)
    {
        while (!stop.IsCancellationRequested)
        {
            try
            {
                if (await model.Backend.Call<CreateProgress?>("creating") is { } p && p.TotalBytes > 0)
                {
                    Progress = (double)p.HashedBytes / p.TotalBytes;
                    ProgressText = S.T("create.reading", ("percent", Format.Percent(p.HashedBytes, p.TotalBytes)), ("done", Format.Size(p.HashedBytes, S)), ("total", Format.Size(p.TotalBytes, S)));
                }
                await Task.Delay(300, stop);
            }
            catch (Exception e) when (e is EngineError or TaskCanceledException) { return; }
        }
    }

    /// <summary>The dialog closed: what is being read is let go.</summary>
    public void Cancel()
    {
        if (Making) _ = model.Backend.Send("cancel_create").ContinueWith(_ => { });
    }
}
