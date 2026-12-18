using System.Collections.ObjectModel;

namespace BitSpringTorrent.Core;

/// <summary>What the inspector shows of the torrent picked last: read like an instrument, as
/// the Mac's Inspector.swift has it.</summary>
public sealed class InspectorPanel : Observable
{
    public const int Columns = 46, Rows = 9;

    private bool shown;
    private string id = "", crumbCategory = "", folder = "", title = "", size = "", files = "", stateWords = "", peers = "";
    private string bigNumber = "", bigUnit = "", left = "", upRate = "", received = "", sent = "", ratio = "", promise = "";
    private bool privateTorrent, promiseAlarm, canWatch, running;
    private Tone tone;
    private PieceCells mosaic = PieceCells.Empty;
    private int? playFile;

    public bool Shown { get => shown; private set { if (Set(ref shown, value)) Changed(nameof(Empty)); } }
    public bool Empty => !Shown;
    public string Id { get => id; private set => Set(ref id, value); }
    public string CrumbCategory { get => crumbCategory; private set { if (Set(ref crumbCategory, value)) Changed(nameof(HasCategory)); } }
    public bool HasCategory => CrumbCategory.Length > 0;
    public string Folder { get => folder; private set => Set(ref folder, value); }
    public string Title { get => title; private set => Set(ref title, value); }
    public string Size { get => size; private set => Set(ref size, value); }
    public string Files { get => files; private set => Set(ref files, value); }
    public bool Private { get => privateTorrent; private set => Set(ref privateTorrent, value); }
    public Tone Tone { get => tone; private set => Set(ref tone, value); }
    public string StateWords { get => stateWords; private set => Set(ref stateWords, value); }
    public bool Running { get => running; private set => Set(ref running, value); }
    public string Peers { get => peers; private set => Set(ref peers, value); }
    public string BigNumber { get => bigNumber; private set => Set(ref bigNumber, value); }
    public string BigUnit { get => bigUnit; private set => Set(ref bigUnit, value); }
    /// <summary>"22 min" beside the readout while it downloads; empty otherwise.</summary>
    public string Left { get => left; private set { if (Set(ref left, value)) Changed(nameof(HasLeft)); } }
    public bool HasLeft => Left.Length > 0;
    public string UpRate { get => upRate; private set { if (Set(ref upRate, value)) Changed(nameof(HasUpRate)); } }
    public bool HasUpRate => UpRate.Length > 0;
    public PieceCells Mosaic { get => mosaic; private set { if (!value.Same(mosaic)) { mosaic = value; Changed(); } } }
    public string Received { get => received; private set => Set(ref received, value); }
    public string Sent { get => sent; private set => Set(ref sent, value); }
    public string Ratio { get => ratio; private set => Set(ref ratio, value); }
    /// <summary>The line under the display: how much of a film is there from its start, or
    /// what is wrong.</summary>
    public string Promise { get => promise; private set { if (Set(ref promise, value)) Changed(nameof(HasPromise)); } }
    public bool HasPromise => Promise.Length > 0;
    public bool PromiseAlarm { get => promiseAlarm; private set => Set(ref promiseAlarm, value); }
    /// <summary>There is a video to watch while it downloads.</summary>
    public bool CanWatch { get => canWatch; private set => Set(ref canWatch, value); }
    public int? PlayFile { get => playFile; private set => Set(ref playFile, value); }
    public TorrentState State { get; private set; }

    private bool moving;
    /// <summary>Its files are being moved: the move can be called off.</summary>
    public bool Moving { get => moving; private set => Set(ref moving, value); }

    public ObservableCollection<FileRow> FileRows { get; } = [];
    public ObservableCollection<PeerRow> PeerRows { get; } = [];
    public ObservableCollection<TrackerRow> TrackerRows { get; } = [];
    public ObservableCollection<WebSeedRow> WebSeedRows { get; } = [];
    public ObservableCollection<string> Tags { get; } = [];

    private string filesCount = "", peersCount = "", trackersCount = "";
    public string FilesCount { get => filesCount; private set => Set(ref filesCount, value); }
    public string PeersCount { get => peersCount; private set => Set(ref peersCount, value); }
    public string TrackersCount { get => trackersCount; private set => Set(ref trackersCount, value); }

    public void Clear() => Shown = false;

    private Strings S = null!;

    public void Update(TorrentSummary t, TorrentDetails? d, Strings s)
    {
        S = s;
        if (d != null && d.Summary.Id != t.Id) d = null;
        if (Id != t.Id)
        {
            FileRows.Clear();
            PeerRows.Clear();
            TrackerRows.Clear();
            WebSeedRows.Clear();
        }
        if (!Tags.SequenceEqual(t.Tags))
        {
            Tags.Clear();
            foreach (var tag in t.Tags) Tags.Add(tag);
        }
        Id = t.Id;
        Shown = true;
        State = t.State;
        CrumbCategory = t.Category ?? "";
        Folder = ShortFolder(t.OutputFolder);
        Title = t.Name;
        Size = Format.Size(t.TotalBytes, s);
        Files = d != null ? s.Plural("add.files", d.Files.Count) : "";
        Private = d?.Private ?? false;
        Tone = t.IsAway ? Tone.Idle : Tones.Of(t.State);
        Running = t.State.IsRunning();
        StateWords = t.IsAway ? s.T(t.AwayKeys.Words)
            : t.State == TorrentState.Downloading && t.InOrder ? s.T("mac.inOrder")
            : t.State == TorrentState.Moving && t.Moving is { } m ? s.T("move.running", ("percent", Format.Percent(m.MovedBytes, m.TotalBytes)), ("moved", Format.Size(m.MovedBytes, s)), ("total", Format.Size(m.TotalBytes, s)))
            : s.T("state." + StateKey(t.State));
        Peers = Running ? s.T("mac.peersOf", ("connected", t.PeersConnected), ("seen", Math.Max(t.PeersSeen, t.PeersConnected))) : "";
        (BigNumber, BigUnit) = t.State switch
        {
            TorrentState.Downloading => Format.SpeedParts(t.DownloadSpeed, s),
            TorrentState.Seeding => Format.SpeedParts(t.UploadSpeed, s),
            _ => (Format.Percent(t.ProgressBytes, t.TotalBytes).Replace(" %", "") is { Length: > 0 } p ? p : "0", "%"),
        };
        Left = t.State == TorrentState.Downloading && t.EtaSecs != null ? Format.Eta(t.EtaSecs, s) : "";
        UpRate = t.UploadSpeed > 0 && t.State == TorrentState.Downloading ? "↑ " + Format.Speed(t.UploadSpeed, s) : "";
        Mosaic = PieceCells.Of(d?.Pieces ?? t.Pieces, t.Fraction, Columns * Rows, Tones.Lit(t.State), d?.PiecesChosen);
        Received = s.T("details.of", ("done", Format.Size(t.ProgressBytes, s)), ("total", Format.Size(t.TotalBytes, s)));
        Sent = Format.Size(t.UploadedBytes, s);
        Ratio = Format.Ratio(t.UploadedBytes, Math.Max(t.ProgressBytes, 1), s) is { Length: > 0 } r ? r : "0";

        PlayFile = d?.PlayFile;
        CanWatch = d is { PlayFile: { } pf } && d.Files.FirstOrDefault(f => f.Index == pf)?.Kind == MediaKind.Video;
        if (t.IsAway)
        {
            // A disk that is away is waited for: nothing is wrong that is to be put right.
            Promise = s.T(t.AwayKeys.Hint);
            PromiseAlarm = false;
        }
        else if (t.State == TorrentState.Error && t.Error != null)
        {
            Promise = t.Error;
            PromiseAlarm = true;
        }
        else
        {
            PromiseAlarm = false;
            // Why nothing is coming, if nothing is: after how much of a film is there, which
            // is then all there is of it for now.
            var holdup = t.Holdup is { } held ? s.T("holdup." + held.Why) : "";
            var there = t.InOrder && t.State is TorrentState.Downloading or TorrentState.Paused && d is { PlayFile: { } file } && Ahead(d, file) is > 0.005 and var ahead
                ? s.T("mac.ahead", ("percent", $"{(int)(ahead * 100)} %"))
                : "";
            Promise = there.Length > 0 && holdup.Length > 0 ? $"{there}. {holdup}" : there + holdup;
        }

        FilesCount = d != null ? d.Files.Count.ToString() : "";
        PeersCount = t.PeersConnected > 0 ? t.PeersConnected.ToString() : "";
        TrackersCount = d is { Trackers.Count: > 0 } ? d.Trackers.Count.ToString() : "";
        Moving = t.State == TorrentState.Moving;
        if (d != null)
        {
            Sync(FileRows, d.Files, f => f.Index, (r, f) => r.Index == f.Index, f => new FileRow(f.Index), (r, f) => r.Update(f, s));
            Replace(PeerRows, d.Peers.Select(p => new PeerRow(p.Address, p.Client ?? "", p.Connection?.ToUpperInvariant() ?? "", Format.Size(p.DownloadedBytes, s), Format.Size(p.UploadedBytes, s))).ToList());
            Replace(TrackerRows, d.Trackers.Select(tr => new TrackerRow(
                tr.Url,
                s.T("trackers.is." + TrackerKey(tr.Status)),
                Swarm(tr, s),
                tr.Status == TrackerStatus.Working,
                tr.Status is TrackerStatus.Failed,
                tr.Tier)).ToList());
            Replace(WebSeedRows, d.WebSeeds.Select(w => new WebSeedRow(
                w.Url,
                S.T("webseeds.is." + w.Status.ToString().ToLowerInvariant()),
                w.DownloadedBytes > 0 ? Format.Size(w.DownloadedBytes, S) : "",
                w.Status == WebSeedStatus.Working,
                w.Status == WebSeedStatus.Failed)).ToList());
        }
    }

    /// <summary>What a tracker said of the swarm: its seeds and leeches, and how many fetched
    /// the torrent whole, of one that was asked how the swarm stands and said.</summary>
    public static string Swarm(TrackerEntry tr, Strings s)
    {
        var peers = tr.Seeders is { } seeds && tr.Leechers is { } leeches ? $"{seeds} / {leeches}" : "";
        var fetched = tr.Downloaded is { } n ? s.T("trackers.downloadedN", ("n", n.ToString())) : "";
        return peers.Length > 0 && fetched.Length > 0 ? $"{peers} · {fetched}" : peers + fetched;
    }

    /// <summary>The last two folders of a path: "Media \ Films".</summary>
    public static string ShortFolder(string path)
    {
        var parts = path.Split(['/', '\\'], StringSplitOptions.RemoveEmptyEntries);
        return string.Join(" \\ ", parts.TakeLast(2));
    }

    /// <summary>How much of a file is on disk in one run from its first byte, 0..1.</summary>
    public static double? Ahead(TorrentDetails d, int file)
    {
        var files = d.Files.OrderBy(f => f.Index).ToList();
        var f = files.FirstOrDefault(x => x.Index == file);
        if (f == null || f.Length == 0 || d.Pieces.Length == 0) return null;
        var total = files.Aggregate(0UL, (a, x) => a + x.Length);
        var start = files.TakeWhile(x => x.Index != file).Aggregate(0UL, (a, x) => a + x.Length);
        var per = (double)total / d.Pieces.Length;
        var run = (int)(start / per);
        while (run < d.Pieces.Length && d.Pieces[run] == 255) run++;
        var bytes = run * per - start;
        return Math.Min(1, Math.Max(0, bytes / f.Length));
    }

    public static string StateKey(TorrentState s) => s switch
    {
        TorrentState.Checking => "checking",
        TorrentState.Downloading => "downloading",
        TorrentState.Seeding => "seeding",
        TorrentState.Queued => "queued",
        TorrentState.Paused => "paused",
        TorrentState.Completed => "completed",
        TorrentState.Moving => "moving",
        _ => "error",
    };

    private static string TrackerKey(TrackerStatus s) => s.ToString().ToLowerInvariant();

    /// <summary>Rows kept by key and changed in place; new ones added, gone ones removed, the
    /// order as <paramref name="items"/> has it.</summary>
    internal static void Sync<TRow, TItem, TKey>(ObservableCollection<TRow> rows, IReadOnlyList<TItem> items, Func<TItem, TKey> key,
        Func<TRow, TItem, bool> same, Func<TItem, TRow> make, Action<TRow, TItem> update) where TKey : notnull
    {
        for (var i = 0; i < items.Count; i++)
        {
            var item = items[i];
            var at = -1;
            for (var j = i; j < rows.Count; j++)
                if (same(rows[j], item)) { at = j; break; }
            if (at < 0)
            {
                var row = make(item);
                update(row, item);
                rows.Insert(i, row);
            }
            else
            {
                if (at != i) rows.Move(at, i);
                update(rows[i], item);
            }
        }
        while (rows.Count > items.Count) rows.RemoveAt(rows.Count - 1);
    }

    private static void Replace<T>(ObservableCollection<T> rows, List<T> items)
    {
        if (rows.SequenceEqual(items)) return;
        rows.Clear();
        foreach (var i in items) rows.Add(i);
    }
}

/// <summary>The session's bar: speeds and their limits, the last minute's graph, the port,
/// DHT and peers, which set of limits holds.</summary>
public sealed class SessionPanel : Observable
{
    private string down = "0", downUnit = "", downOf = "", up = "0", upUnit = "", upOf = "", port = "", dht = "", peers = "", limits = "";
    private bool portOpen, second;
    private double[] downGraph = [], upGraph = [];

    public string Down { get => down; private set => Set(ref down, value); }
    public string DownUnit { get => downUnit; private set => Set(ref downUnit, value); }
    public string DownOf { get => downOf; private set => Set(ref downOf, value); }
    public string Up { get => up; private set => Set(ref up, value); }
    public string UpUnit { get => upUnit; private set => Set(ref upUnit, value); }
    public string UpOf { get => upOf; private set => Set(ref upOf, value); }
    public string Port { get => port; private set => Set(ref port, value); }
    public bool PortOpen { get => portOpen; private set => Set(ref portOpen, value); }
    public string Dht { get => dht; private set { if (Set(ref dht, value)) Changed(nameof(HasDht)); } }
    public bool HasDht => Dht.Length > 0;
    public string Peers { get => peers; private set => Set(ref peers, value); }
    /// <summary>"Usual limits" or "Second set": the key that opens the limits.</summary>
    public string Limits { get => limits; private set => Set(ref limits, value); }
    public bool Second { get => second; private set => Set(ref second, value); }
    /// <summary>The last minute's speeds, 0..1 of the largest, oldest first.</summary>
    public double[] DownGraph { get => downGraph; private set { downGraph = value; Changed(); } }
    public double[] UpGraph { get => upGraph; private set { upGraph = value; Changed(); } }

    public void Update(SessionSummary x, IReadOnlyList<(ulong Down, ulong Up)> history, Strings s)
    {
        (Down, DownUnit) = Parts(x.DownloadSpeed, s);
        (Up, UpUnit) = Parts(x.UploadSpeed, s);
        DownOf = x.DownloadLimit is { } dl ? s.T("mac.of", ("limit", Format.Rate(dl, s))) : s.T("limit.none");
        UpOf = x.UploadLimit is { } ul ? s.T("mac.of", ("limit", Format.Rate(ul, s))) : s.T("limit.none");
        // With the one network everything goes by away, there is no port to come to.
        Port = x.NetworkAway ? s.T("status.networkAway") : x.ListenPort is { } p ? s.T("status.port", ("port", p)) : s.T("status.noPort");
        PortOpen = x.ListenPort != null && !x.ProviderNat && !x.NetworkAway;
        Dht = x.DhtNodes is { } n ? s.Plural("status.dht", n) : "";
        Peers = s.Plural("status.peers", (int)x.PeersConnected);
        Second = x.AltLimits;
        Limits = s.T(x.AltLimits ? "mac.limitsKey.second" : "mac.limitsKey.usual");
        var top = Math.Max(1, history.Count == 0 ? 1 : history.Max(h => Math.Max(h.Down, h.Up)));
        DownGraph = [.. history.Select(h => (double)h.Down / top)];
        UpGraph = [.. history.Select(h => (double)h.Up / top)];
    }

    private static (string, string) Parts(ulong speed, Strings s)
    {
        var (n, u) = Format.SpeedParts(speed, s);
        return (speed > 0 ? n : "0", u);
    }
}
