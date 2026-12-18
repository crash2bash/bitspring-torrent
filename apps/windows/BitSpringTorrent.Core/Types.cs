using System.Text.Json.Serialization;

namespace BitSpringTorrent.Core;

// The engine's types (crates/engine/src/model.rs, care.rs, settings.rs, schedule.rs) as JSON
// brings them: snake_case on the wire (Wire's naming policy), PascalCase here. The same as
// apps/apple/TorrentKit/Sources/TorrentCore/Types.swift, field for field.

[JsonConverter(typeof(JsonStringEnumConverter<TorrentState>))]
public enum TorrentState
{
    [JsonStringEnumMemberName("checking")] Checking,
    [JsonStringEnumMemberName("downloading")] Downloading,
    [JsonStringEnumMemberName("seeding")] Seeding,
    [JsonStringEnumMemberName("queued")] Queued,
    [JsonStringEnumMemberName("paused")] Paused,
    [JsonStringEnumMemberName("completed")] Completed,
    [JsonStringEnumMemberName("moving")] Moving,
    [JsonStringEnumMemberName("error")] Error,
}

public static class TorrentStates
{
    /// <summary>Talking to peers right now (so "pause" is what makes sense for it).</summary>
    public static bool IsRunning(this TorrentState s) =>
        s is TorrentState.Downloading or TorrentState.Seeding or TorrentState.Checking;
}

[JsonConverter(typeof(JsonStringEnumConverter<Priority>))]
public enum Priority
{
    [JsonStringEnumMemberName("low")] Low,
    [JsonStringEnumMemberName("normal")] Normal,
    [JsonStringEnumMemberName("high")] High,
}

/// <summary>For how long a torrent that has everything goes on giving it to others:
/// <c>{"rule": "common" | "forever" | "own", "ratio", "minutes"}</c>.</summary>
public sealed record SeedRule
{
    public string Rule { get; init; } = "common";
    public float? Ratio { get; init; }
    public uint? Minutes { get; init; }

    public static readonly SeedRule Common = new();
    public static readonly SeedRule Forever = new() { Rule = "forever" };
    public static SeedRule Own(float? ratio, uint? minutes) => new() { Rule = "own", Ratio = ratio, Minutes = minutes };
}

public sealed record MoveView
{
    public ulong MovedBytes { get; init; }
    public ulong TotalBytes { get; init; }
}

public sealed record CheckResult
{
    public bool Asked { get; init; }
    public ulong FinishedAt { get; init; }
    public ulong TookMs { get; init; }
    public ulong CheckedBytes { get; init; }
    public uint TotalPieces { get; init; }
    public uint GoodPieces { get; init; }
    public uint LostPieces { get; init; }
    public ulong LostBytes { get; init; }
    public uint FoundPieces { get; init; }
    public ulong FoundBytes { get; init; }
    public int LostFiles { get; init; }
    public List<string> LostNames { get; init; } = [];
}

/// <summary>Why nothing is coming to a torrent that is downloading. <c>Why</c> is one of
/// <c>no_peers</c>, <c>nobody_has_it</c>, <c>all_choking</c>, <c>peers_silent</c>, and has
/// its words by <c>holdup.&lt;why&gt;</c>; one that is not known yet is no reason not to read
/// the rest.</summary>
public sealed record Holdup
{
    public string Why { get; init; } = "";
    /// <summary>The pieces no peer has, or the peers that do not send or answer; 0 of
    /// nobody.</summary>
    public uint Count { get; init; }
}

/// <summary>One row of the list.</summary>
public sealed record TorrentSummary
{
    public string Id { get; init; } = "";
    public int Order { get; init; }
    public string Name { get; init; } = "";
    public string? Category { get; init; }
    public List<string> Tags { get; init; } = [];
    public TorrentState State { get; init; }
    public string? Error { get; init; }
    public ulong ProgressBytes { get; init; }
    public ulong TotalBytes { get; init; }
    public ulong UploadedBytes { get; init; }
    public ulong SeededSecs { get; init; }
    public SeedRule Seeding { get; init; } = SeedRule.Common;
    public float? SeedRatio { get; init; }
    public uint? SeedMinutes { get; init; }
    public bool SeededEnough { get; init; }
    public ulong DownloadSpeed { get; init; }
    public ulong UploadSpeed { get; init; }
    public ulong? EtaSecs { get; init; }
    public uint PeersConnected { get; init; }
    public uint PeersSeen { get; init; }
    public string OutputFolder { get; init; } = "";
    public Priority Priority { get; init; } = Priority.Normal;
    public uint? DownloadLimit { get; init; }
    public uint? UploadLimit { get; init; }
    public ulong? DownloadShare { get; init; }
    public ulong? UploadShare { get; init; }
    /// <summary>What is chosen for download, cut into equal stretches: how much of each is
    /// there, 0-255.</summary>
    [JsonConverter(typeof(BytesAsNumbers))]
    public byte[] Pieces { get; init; } = [];
    public bool InOrder { get; init; }
    /// <summary>With everything here, it shows it to its peers a piece at a time ("super
    /// seeding"), so that what goes up goes to pieces the others have not.</summary>
    public bool SuperSeed { get; init; }
    public CheckResult? Check { get; init; }
    public MoveView? Moving { get; init; }
    /// <summary>It stands still because nothing of its files is where they are kept (a disk
    /// that is away); it is as it was by itself when they are back.</summary>
    public bool Away { get; init; }
    /// <summary>Of one that is away: the folder its files were in is there, without them.
    /// They were moved or deleted, and no disk is away.</summary>
    public bool FilesGone { get; init; }
    /// <summary>The one reason nothing is coming in, when nothing is and it is
    /// downloading.</summary>
    public Holdup? Holdup { get; init; }

    /// <summary>Its disk is away.</summary>
    [JsonIgnore]
    public bool IsAway => State == TorrentState.Error && Away;

    /// <summary>Its files are gone from where they were, and the disk they were on is
    /// there.</summary>
    [JsonIgnore]
    public bool IsGone => IsAway && FilesGone;

    /// <summary>The words for why it waits, and the longer ones for pointing at it.</summary>
    [JsonIgnore]
    public (string Words, string Hint) AwayKeys => IsGone ? ("state.gone", "away.gone") : ("state.away", "away.waits");

    /// <summary>0..1 of what is chosen for download.</summary>
    [JsonIgnore]
    public double Fraction => TotalBytes > 0 ? Math.Min(1, (double)ProgressBytes / TotalBytes) : 0;

    /// <summary>All that was chosen of it is here, and known to be: it has something to
    /// show a piece at a time.</summary>
    [JsonIgnore]
    public bool HasEverything =>
        TotalBytes > 0 && ProgressBytes >= TotalBytes && State is not (TorrentState.Checking or TorrentState.Moving or TorrentState.Error);
}

[JsonConverter(typeof(JsonStringEnumConverter<MediaKind>))]
public enum MediaKind
{
    [JsonStringEnumMemberName("video")] Video,
    [JsonStringEnumMemberName("audio")] Audio,
}

public sealed record FileEntry
{
    public int Index { get; init; }
    public string Path { get; init; } = "";
    public ulong Length { get; init; }
    public ulong ProgressBytes { get; init; }
    public bool Included { get; init; }
    public Priority Priority { get; init; } = Priority.Normal;
    public MediaKind? Kind { get; init; }

    /// <summary>The file's own name, without the folders of the torrent.</summary>
    [JsonIgnore]
    public string Name => Path.Split('/').LastOrDefault(p => p.Length > 0) ?? Path;
}

public sealed record PeerEntry
{
    public string Address { get; init; } = "";
    public string? Client { get; init; }
    public string? Connection { get; init; }
    public ulong DownloadedBytes { get; init; }
    public ulong UploadedBytes { get; init; }
}

[JsonConverter(typeof(JsonStringEnumConverter<TrackerStatus>))]
public enum TrackerStatus
{
    [JsonStringEnumMemberName("idle")] Idle,
    [JsonStringEnumMemberName("waiting")] Waiting,
    [JsonStringEnumMemberName("asking")] Asking,
    [JsonStringEnumMemberName("working")] Working,
    [JsonStringEnumMemberName("failed")] Failed,
    [JsonStringEnumMemberName("refused")] Refused,
    [JsonStringEnumMemberName("unsupported")] Unsupported,
    [JsonStringEnumMemberName("standby")] Standby,
}

public sealed record TrackerEntry
{
    public string Url { get; init; } = "";
    public uint Tier { get; init; }
    public TrackerStatus Status { get; init; }
    public string? Message { get; init; }
    public uint? Peers { get; init; }
    public uint? Seeders { get; init; }
    public uint? Leechers { get; init; }
    /// <summary>How many times the torrent was fetched whole, by the tracker's count: known of
    /// one that was asked how the swarm stands, and said.</summary>
    public uint? Downloaded { get; init; }
    public ulong? LastAt { get; init; }
    public ulong? NextInSecs { get; init; }
}

[JsonConverter(typeof(JsonStringEnumConverter<WebSeedStatus>))]
public enum WebSeedStatus
{
    [JsonStringEnumMemberName("idle")] Idle,
    [JsonStringEnumMemberName("working")] Working,
    [JsonStringEnumMemberName("failed")] Failed,
    [JsonStringEnumMemberName("refused")] Refused,
    [JsonStringEnumMemberName("unsupported")] Unsupported,
}

public sealed record WebSeedEntry
{
    public string Url { get; init; } = "";
    public WebSeedStatus Status { get; init; }
    public string? Message { get; init; }
    public ulong DownloadedBytes { get; init; }
}

/// <summary>Everything about one torrent, for the inspector.</summary>
public sealed record TorrentDetails
{
    public TorrentSummary Summary { get; init; } = new();
    public List<FileEntry> Files { get; init; } = [];
    public List<TrackerEntry> Trackers { get; init; } = [];
    public List<WebSeedEntry> WebSeeds { get; init; } = [];
    public bool Private { get; init; }
    public List<PeerEntry> Peers { get; init; } = [];
    public uint TotalPieces { get; init; }
    public uint PieceLength { get; init; }
    /// <summary>The whole torrent, first byte to last, in fine stretches: how much of each is
    /// on disk.</summary>
    [JsonConverter(typeof(BytesAsNumbers))]
    public byte[] Pieces { get; init; } = [];
    /// <summary>Which stretches hold something chosen for download; empty when every file
    /// is chosen.</summary>
    public List<bool> PiecesChosen { get; init; } = [];
    public int? PlayFile { get; init; }
}

public sealed record OwnAddress
{
    public string Ip { get; init; } = "";
    public bool Router { get; init; }
    public bool Tracker { get; init; }
    public int Peers { get; init; }
    public bool Itself { get; init; }
    public bool Inner { get; init; }
}

public sealed record SessionSummary
{
    public ulong DownloadSpeed { get; init; }
    public ulong UploadSpeed { get; init; }
    public ulong DownloadedBytes { get; init; }
    public ulong UploadedBytes { get; init; }
    public uint PeersConnected { get; init; }
    public ushort? ListenPort { get; init; }
    public int? DhtNodes { get; init; }
    public uint? DownloadLimit { get; init; }
    public uint? UploadLimit { get; init; }
    public bool AltLimits { get; init; }
    public uint? OtherDownloadLimit { get; init; }
    public uint? OtherUploadLimit { get; init; }
    public ulong? AltSwitchAt { get; init; }
    public int? ActiveDownloads { get; init; }
    public List<OwnAddress> OwnAddresses { get; init; } = [];
    public ulong PeersPassedOver { get; init; }
    public bool ProviderNat { get; init; }
    /// <summary>The one network everything goes by is away: nothing is sent, nobody can
    /// come.</summary>
    public bool NetworkAway { get; init; }
    /// <summary>How many ranges of addresses are kept out: the list's of the settings and
    /// those named by hand, those that touch being one.</summary>
    public int KeptOut { get; init; }
    /// <summary>The list of the settings could not be read, or names no address: why.</summary>
    public string? IpFilterFailed { get; init; }
    /// <summary>Lines of the list that were not understood.</summary>
    public int IpFilterLinesUnread { get; init; }
}

public sealed record Category
{
    public string Name { get; init; } = "";
    public string? Folder { get; init; }
}

/// <summary>The list and the session at one moment.</summary>
public sealed record Snapshot
{
    public List<TorrentSummary> Torrents { get; init; } = [];
    public SessionSummary Session { get; init; } = new();
    public List<Category> Categories { get; init; } = [];
    public int FeedsUnread { get; init; }
}

/// <summary>Where a torrent comes from: <c>{"kind": "link" | "path" | "previewed", "value"}</c>.
/// Also what the door's "incoming" command answers (link or path).</summary>
public sealed record Source
{
    public string Kind { get; init; } = "link";
    public string Value { get; init; } = "";

    /// <summary>A magnet link, the address of a .torrent file, or an info hash.</summary>
    public static Source Link(string v) => new() { Kind = "link", Value = v };
    /// <summary>A .torrent file on this machine.</summary>
    public static Source FilePath(string v) => new() { Kind = "path", Value = v };
    /// <summary>A torrent open in the add dialog, by id.</summary>
    public static Source Previewed(string id) => new() { Kind = "previewed", Value = id };
}

/// <summary>A torrent looked at but not added: what the add dialog shows.</summary>
public sealed record Preview
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public ulong TotalBytes { get; init; }
    public List<FileEntry> Files { get; init; } = [];
    public string OutputFolder { get; init; } = "";
    public int? PlayFile { get; init; }
    public List<int> ExistingFiles { get; init; } = [];
}

public sealed record AddOptions
{
    public string? Folder { get; init; }
    public List<int>? OnlyFiles { get; init; }
    public bool Paused { get; init; }
    public bool OverExisting { get; init; }
    public bool InOrder { get; init; }
    public string? Category { get; init; }
    public List<string> Tags { get; init; } = [];
}

public sealed record AddOutcome
{
    public string Id { get; init; } = "";
    public bool AlreadyPresent { get; init; }
}

/// <summary>A stretch of the week in which the second set of speed limits holds. One that
/// ends before it begins (23:00 to 07:00) ends the next morning; the days are the ones it
/// begins on.</summary>
public sealed record Span
{
    /// <summary>Monday first.</summary>
    public List<bool> Days { get; init; } = [false, false, false, false, false, false, false];
    /// <summary>Minutes from midnight.</summary>
    public ushort From { get; init; }
    public ushort To { get; init; }
}

public sealed record Schedule
{
    public bool On { get; init; }
    public List<Span> Spans { get; init; } = [];

    /// <summary>Whether the second set holds at a minute of the week (Monday 00:00 is 0), as
    /// the engine's schedule.rs decides it.</summary>
    public bool Holds(int minuteOfWeek)
    {
        const int day = 24 * 60;
        var d = minuteOfWeek / day % 7;
        var minute = minuteOfWeek % day;
        return Spans.Any(span =>
        {
            int from = span.From, to = span.To;
            if (from < to) return span.Days[d] && minute >= from && minute < to;
            // Past midnight: from `from` on its day to `to` the next, or the whole day round.
            var yesterday = (d + 6) % 7;
            return (span.Days[d] && minute >= from) || (span.Days[yesterday] && minute < to);
        });
    }
}

public sealed record WatchFolder
{
    public string Folder { get; init; } = "";
    public string? Category { get; init; }
}

/// <summary>What a torrent that hardly moves is: one that downloads with less than so many
/// bytes a second coming, or has everything with less than so many going, for so many
/// seconds on end.</summary>
public sealed record Slow
{
    public uint Download { get; init; } = 2 * 1024;
    public uint Upload { get; init; } = 2 * 1024;
    public uint Secs { get; init; } = 60;
}

/// <summary>The settings, every field the engine has (settings.rs), so that saving them
/// changes only what was changed. Optionals are written as null.</summary>
public sealed record Settings
{
    public string DownloadFolder { get; init; } = "";
    public ushort ListenPort { get; init; }
    public bool Upnp { get; init; }
    public bool Utp { get; init; }
    public bool Dht { get; init; }
    public bool LocalDiscovery { get; init; }
    public bool LocalTrackers { get; init; }
    public bool AnnounceEveryTracker { get; init; }
    public bool AnnounceEveryTier { get; init; }
    public uint? DownloadLimit { get; init; }
    public uint? UploadLimit { get; init; }
    public uint? AltDownloadLimit { get; init; }
    public uint? AltUploadLimit { get; init; }
    public bool AltLimits { get; init; }
    public Schedule AltSchedule { get; init; } = new();
    public List<Category> Categories { get; init; } = [];
    public List<WatchFolder> Watch { get; init; } = [];
    public List<string> RecentFolders { get; init; } = [];
    public int? ActiveDownloads { get; init; }
    /// <summary>How many that have everything seed at once; null for all of them.</summary>
    public int? ActiveUploads { get; init; }
    /// <summary>How many run at once, downloading and seeding together; null for no such limit.</summary>
    public int? ActiveTorrents { get; init; }
    /// <summary>All a file will be long is set aside on its disk from the first. From the
    /// next start.</summary>
    public bool Preallocate { get; init; }
    /// <summary>A file that is not all here yet goes by its name with ".!bst" after it, and
    /// by its own when the last of it is written. From the next start.</summary>
    public bool MarkUnfinished { get; init; }
    /// <summary>One that runs and hardly moves takes no place in the line; null for every
    /// running one taking its place.</summary>
    public Slow? Slow { get; init; }
    public float? SeedRatio { get; init; }
    public uint? SeedMinutes { get; init; }
    /// <summary>One that has given nothing to anybody for so many minutes has seeded enough.</summary>
    public uint? SeedIdleMinutes { get; init; }
    /// <summary>What becomes of one that has seeded enough: <c>stop</c>, <c>remove</c>,
    /// <c>remove_with_files</c> or <c>super_seed</c>.</summary>
    public string SeededThen { get; init; } = "stop";
    public bool SeedInBackground { get; init; }
    public int? PeersPerTorrent { get; init; }
    /// <summary>Peers of all the torrents together; null for the engine's own number. From
    /// the next start.</summary>
    public int? Connections { get; init; }
    /// <summary>To how many peers of one torrent pieces are given at once. From the next start.</summary>
    public int? UploadSlots { get; init; }
    /// <summary>To how many peers of all the torrents together pieces are given at once;
    /// null for no such limit. From the next start.</summary>
    public int? UploadSlotsAll { get; init; }
    /// <summary>The class what goes between peers and us is marked with (DSCP, 0 to 63);
    /// null for no mark. From the next start. Windows marks nothing without a policy of
    /// its own.</summary>
    public int? Dscp { get; init; }
    /// <summary>Trackers every torrent added from now on is given besides its own: an
    /// address each, and an empty one before the next tier.</summary>
    public List<string> TrackersForNew { get; init; } = [];
    /// <summary>Names of files that are not fetched unless asked for: as they are, or
    /// with * and ? in them.</summary>
    public List<string> SkippedNames { get; init; } = [];
    public string? Proxy { get; init; }
    /// <summary>How trackers are asked, where that is not as everything else is: a proxy of
    /// their own, written as <see cref="Proxy"/> is, or <c>direct</c>. Feeds and .torrent
    /// files fetched by a link go the same way. From the next start.</summary>
    public string? ProxyTrackers { get; init; }
    /// <summary>Everything goes by this network and no other (a VPN's, by the system's
    /// name for it).</summary>
    public string? Network { get; init; }
    /// <summary>Whether what goes between peers and us is hidden: <c>preferred</c>,
    /// <c>required</c> or <c>off</c>. From the next start.</summary>
    public string Encryption { get; init; } = "preferred";
    /// <summary>The engine does not say what client it is. From the next start.</summary>
    public bool Anonymous { get; init; }
    /// <summary>A file of addresses to have nothing to do with, kept by somebody else.</summary>
    public string? IpFilter { get; init; }
    /// <summary>Addresses kept out by hand. Changed with "ban" and "unban", not with the
    /// other settings.</summary>
    public List<string> Banned { get; init; } = [];
    public string? VideoPlayer { get; init; }
}

public sealed record SettingsView
{
    public Settings Settings { get; init; } = new();
    public bool RestartPending { get; init; }
}

/// <summary>Something the engine did by itself.</summary>
public sealed record Notice
{
    public string Kind { get; init; } = "";
    public string? File { get; init; }
    public string? Name { get; init; }
    public string? Why { get; init; }
    public string? Rule { get; init; }
    public string? Title { get; init; }

    public string Text(Strings s) => Kind switch
    {
        "watch_added" => s.T("watch.added", ("name", Name ?? "")),
        "watch_failed" => s.T("watch.failed", ("file", File ?? ""), ("why", Why ?? "")),
        "feed_added" => s.T("rules.added", ("rule", Rule ?? ""), ("title", Title ?? "")),
        _ => s.T("rules.failed", ("rule", Rule ?? ""), ("title", Title ?? ""), ("why", Why ?? "")),
    };
}

/// <summary>What a disk lacks for a torrent's files: what they take there and what it has free.</summary>
public sealed record NoRoom
{
    public ulong Need { get; init; }
    public ulong Free { get; init; }
}

/// <summary>What a move of a torrent's files came to (model.rs's MoveOutcome).</summary>
public sealed record MoveOutcome
{
    public string Folder { get; init; } = "";
    public bool Moved { get; init; }
    public int MovedFiles { get; init; }
    public ulong MovedBytes { get; init; }
    public bool Copied { get; init; }
    /// <summary>Files of the torrent's names found in the new folder, where its own were not
    /// where it had them: nothing was done unless they were taken.</summary>
    public int FoundFiles { get; init; }
    public int LeftBehind { get; init; }
    public NoRoom? NoRoom { get; init; }
    public ulong? ShortBy { get; init; }
}

/// <summary>One entry of a feed: as a rule a torrent, with what is said of it.</summary>
public sealed record FeedItem
{
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    /// <summary>What to add: a magnet link or the address of a .torrent file.</summary>
    public string? Torrent { get; init; }
    public string? Page { get; init; }
    public ulong? Published { get; init; }
    public ulong? Size { get; init; }
    public ulong SeenAt { get; init; }
    /// <summary>It was in the feed the first time the feed was asked: no rule takes it.</summary>
    public bool FirstLook { get; init; }
    public bool Read { get; init; }
    public bool Added { get; init; }
}

/// <summary>A feed of torrents (RSS or Atom) the engine looks at now and then.</summary>
public sealed record Feed
{
    public string Url { get; init; } = "";
    public string Name { get; init; } = "";
    public bool Named { get; init; }
    /// <summary>Newest first, as the feed has them.</summary>
    public List<FeedItem> Items { get; init; } = [];
    public ulong? CheckedAt { get; init; }
    public string? Error { get; init; }
}

/// <summary>What is downloaded from feeds by itself: entries whose title the rule matches.</summary>
public sealed record FeedRule
{
    public string Name { get; init; } = "";
    public bool On { get; init; } = true;
    public string Must { get; init; } = "";
    public string MustNot { get; init; } = "";
    public bool Regex { get; init; }
    /// <summary>The feeds it looks at, by address; none: all of them.</summary>
    public List<string> Feeds { get; init; } = [];
    public bool OncePerEpisode { get; init; }
    public string? Category { get; init; }
    public string? Folder { get; init; }
    public bool Paused { get; init; }
    public ulong MadeAt { get; init; }
    public List<string> Episodes { get; init; } = [];
}

public sealed record FeedsView
{
    public List<Feed> Feeds { get; init; } = [];
    public List<FeedRule> Rules { get; init; } = [];
    public uint EveryMinutes { get; init; } = 15;
    public bool Auto { get; init; } = true;
    public List<string> Checking { get; init; } = [];
}

/// <summary>An entry a rule matches.</summary>
public sealed record RuleMatch
{
    public string Feed { get; init; } = "";
    public string Id { get; init; } = "";
    public string Title { get; init; } = "";
    public string? Episode { get; init; }
    public bool Had { get; init; }
}

/// <summary>A torrent to make of a file or a folder (model.rs's NewTorrent).</summary>
public sealed record NewTorrent
{
    public string Path { get; init; } = "";
    /// <summary>Bytes in a piece, a power of two; null for one that suits the size.</summary>
    public uint? PieceLength { get; init; }
    public bool Private { get; init; }
    /// <summary>As typed, an address to a line; an empty line begins the next tier.</summary>
    public List<string> Trackers { get; init; } = [];
    public List<string> WebSeeds { get; init; } = [];
    public string? Comment { get; init; }
    public string? Source { get; init; }
    /// <summary>Where to write the .torrent file; null to write none.</summary>
    public string? SaveTo { get; init; }
    public bool Seed { get; init; }
}

public sealed record CreatedTorrent
{
    public string Id { get; init; } = "";
    public string Name { get; init; } = "";
    public ulong TotalBytes { get; init; }
    public uint PieceLength { get; init; }
    public uint Pieces { get; init; }
    public int Files { get; init; }
    public string Magnet { get; init; } = "";
    public string? SavedTo { get; init; }
    public bool Seeding { get; init; }
}

/// <summary>What there is to make a torrent of, before any of it is read.</summary>
public sealed record SourceMeasure
{
    public string Name { get; init; } = "";
    public ulong TotalBytes { get; init; }
    public int Files { get; init; }
    public uint PieceLength { get; init; }
}

public sealed record CreateProgress
{
    public ulong HashedBytes { get; init; }
    public ulong TotalBytes { get; init; }
}
