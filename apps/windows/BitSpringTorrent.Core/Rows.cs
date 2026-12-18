namespace BitSpringTorrent.Core;

/// <summary>Which torrents the list shows, as the web interface's filters (src/lib/state.ts).</summary>
public enum Filter { All, Downloading, Seeding, Completed, Paused, Error }

public static class Filters
{
    public static readonly Filter[] All = Enum.GetValues<Filter>();

    /// One that has everything and waits its turn to seed: complete, and no download.
    static bool WaitsToSeed(TorrentSummary t) =>
        t.State == TorrentState.Queued && t.TotalBytes > 0 && t.ProgressBytes >= t.TotalBytes;

    public static bool Matches(this Filter f, TorrentSummary t) => f switch
    {
        Filter.All => true,
        // Those waiting their turn are downloads too: they start by themselves.
        Filter.Downloading => t.State is TorrentState.Downloading or TorrentState.Checking || (t.State == TorrentState.Queued && !WaitsToSeed(t)),
        // "Completed" is about the data, not the activity: a seeding torrent is complete too.
        Filter.Completed => t.State is TorrentState.Completed or TorrentState.Seeding || WaitsToSeed(t),
        Filter.Seeding => t.State == TorrentState.Seeding,
        Filter.Paused => t.State == TorrentState.Paused,
        Filter.Error => t.State == TorrentState.Error,
        _ => true,
    };

    public static string Key(this Filter f) => f switch
    {
        Filter.All => "all",
        Filter.Downloading => "downloading",
        Filter.Seeding => "seeding",
        Filter.Completed => "completed",
        Filter.Paused => "paused",
        _ => "error",
    };
}

/// <summary>One of the filters, as its segment shows it: its words and its count.</summary>
public sealed class FilterItem(Filter filter, string title) : Observable
{
    public Filter Filter { get; } = filter;
    public string Title { get; } = title;
    public bool IsError => Filter == Filter.Error;

    private int count;
    public int Count { get => count; set { if (Set(ref count, value)) Changed(nameof(CountText)); } }
    public string CountText => Count.ToString();

    private bool chosen;
    public bool Chosen { get => chosen; set => Set(ref chosen, value); }
}

/// <summary>A row of the list, kept and changed in place as the torrent changes, so the list
/// keeps its scroll, its selection and its animations from one second to the next.</summary>
public sealed class TorrentRow(string id) : Observable
{
    public const int Cells = 32;

    public string Id { get; } = id;
    public TorrentSummary Summary { get; private set; } = new();

    private string name = "", category = "", size = "", percent = "", down = "", up = "", left = "", problem = "";
    private TorrentState state;
    private Priority priority;
    private bool away;
    private PieceCells pieces = PieceCells.Empty;

    public string Name { get => name; private set => Set(ref name, value); }
    public string Category { get => category; private set { if (Set(ref category, value)) Changed(nameof(HasCategory)); } }
    public bool HasCategory => Category.Length > 0;
    public TorrentState State
    {
        get => state;
        private set
        {
            if (!Set(ref state, value)) return;
            Changed(nameof(Tone));
            Changed(nameof(Quiet));
            Changed(nameof(IsError));
            Changed(nameof(NoteAlarm));
        }
    }
    /// <summary>Its disk is away: it is waited for, and nothing is wrong that is to be put
    /// right.</summary>
    public bool Away { get => away; private set { if (Set(ref away, value)) { Changed(nameof(Tone)); Changed(nameof(NoteAlarm)); } } }
    public Tone Tone => Away ? Tone.Idle : Tones.Of(State);
    /// <summary>Paused or waiting: its name is quieter.</summary>
    public bool Quiet => State is TorrentState.Paused or TorrentState.Queued;
    public bool IsError => State == TorrentState.Error;
    /// <summary>There are words where the speeds would be (<see cref="Problem"/>): what is
    /// wrong, or what is waited for.</summary>
    public bool HasNote => Problem.Length > 0;
    public bool IsFine => Problem.Length == 0;
    /// <summary>The words are of something to be put right, and not of something waited
    /// for.</summary>
    public bool NoteAlarm => IsError && !Away;
    public Priority Priority { get => priority; private set { if (Set(ref priority, value)) Changed(nameof(HasPriority)); } }
    public bool HasPriority => Priority != Priority.Normal;
    public string Size { get => size; private set => Set(ref size, value); }
    public string Percent { get => percent; private set => Set(ref percent, value); }
    public string Down { get => down; private set => Set(ref down, value); }
    public string Up { get => up; private set => Set(ref up, value); }
    public string Left { get => left; private set => Set(ref left, value); }
    public string Problem { get => problem; private set { if (Set(ref problem, value)) { Changed(nameof(HasNote)); Changed(nameof(IsFine)); } } }
    public PieceCells Pieces { get => pieces; private set { if (!value.Same(pieces)) { pieces = value; Changed(); } } }

    public void Update(TorrentSummary t, Strings s)
    {
        Summary = t;
        Name = t.Name;
        Category = t.Category ?? "";
        State = t.State;
        Priority = t.Priority;
        Size = Format.Size(t.TotalBytes, s);
        Percent = Format.Percent(t.ProgressBytes, t.TotalBytes);
        Down = Format.Speed(t.DownloadSpeed, s);
        Up = Format.Speed(t.UploadSpeed, s);
        Left = t.State switch
        {
            TorrentState.Queued => s.T("state.queued"),
            TorrentState.Checking => s.T("state.checking"),
            TorrentState.Moving => s.T("state.moving"),
            TorrentState.Downloading => Format.Eta(t.EtaSecs, s),
            _ => "",
        };
        Away = t.IsAway;
        // Of a disk that is away, in the person's words: it is waited for. And why nothing
        // is coming, where speeds of nothing would be.
        Problem = t.IsAway ? s.T(t.AwayKeys.Words)
            : t.State == TorrentState.Error ? t.Error ?? s.T("state.error")
            : t.Holdup is { } holdup && t.UploadSpeed == 0 ? s.T("holdup." + holdup.Why)
            : "";
        Pieces = PieceCells.Of(t.Pieces, t.Fraction, Cells, Tones.Lit(t.State));
    }
}

/// <summary>A file of the torrent in the inspector.</summary>
public sealed class FileRow(int index) : Observable
{
    public int Index { get; } = index;
    private string name = "", size = "", path = "";
    private int level;
    private bool included, video;
    public string Name { get => name; private set => Set(ref name, value); }
    public string Path { get => path; private set => Set(ref path, value); }
    public string Size { get => size; private set => Set(ref size, value); }
    /// <summary>The priority as lit cells: 0 left out, 1 low or normal, 3 high (PriorityCells).</summary>
    public int Level { get => level; private set => Set(ref level, value); }
    public bool Included { get => included; private set { if (Set(ref included, value)) Changed(nameof(Skipped)); } }
    public bool Skipped => !Included;
    public bool Video { get => video; private set => Set(ref video, value); }
    public FileEntry Entry { get; private set; } = new();

    public void Update(FileEntry f, Strings s)
    {
        Entry = f;
        Name = f.Name;
        Path = f.Path;
        Size = Format.Size(f.Length, s);
        Included = f.Included;
        Level = !f.Included ? 0 : f.Priority switch { Priority.High => 3, Priority.Normal => 1, _ => 1 };
        Video = f.Kind == MediaKind.Video;
    }
}

/// <summary>A peer in the inspector.</summary>
public sealed record PeerRow(string Address, string Client, string Connection, string Down, string Up);

/// <summary>A tracker in the inspector.</summary>
public sealed record TrackerRow(string Url, string Status, string Counts, bool Working, bool Failed, uint Tier);

/// <summary>A web seed in the inspector.</summary>
public sealed record WebSeedRow(string Url, string Status, string Down, bool Working, bool Failed);
