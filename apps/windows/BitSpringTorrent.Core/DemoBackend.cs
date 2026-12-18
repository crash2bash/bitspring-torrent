using System.Text.Json;
using System.Text.Json.Nodes;

namespace BitSpringTorrent.Core;

/// <summary>A stand-in engine for screenshots and work on the window: the torrents of the
/// design, moving as real ones do, answering in the engine's own JSON. It touches no file and
/// no network. Started with <c>--demo</c>. The same as the Mac's DemoBackend.swift.</summary>
public sealed class DemoBackend : IBackend
{
    private const ulong GiB = 1UL << 30, MiB = 1UL << 20, KiB = 1UL << 10;
    private readonly Lock gate = new();
    private readonly DateTime began = DateTime.UtcNow;
    private List<TorrentSummary> torrents;
    private Settings settings;
    private bool alt;

    public DemoBackend()
    {
        static TorrentSummary T(string id, int order, string name, string? cat, TorrentState state, double size, double done,
            double down = 0, double up = 0, uint peers = 0, bool inOrder = false, string? error = null)
        {
            var total = (ulong)(size * GiB);
            return new TorrentSummary
            {
                Id = id, Order = order, Name = name, Category = cat, State = state, Error = error,
                ProgressBytes = (ulong)(total * done), TotalBytes = total, UploadedBytes = (ulong)(total * 0.3),
                DownloadSpeed = (ulong)(down * MiB), UploadSpeed = (ulong)(up * MiB),
                PeersConnected = peers, PeersSeen = peers * 6, OutputFolder = $@"D:\Media\{cat ?? "Downloads"}",
                InOrder = inOrder,
            };
        }
        torrents =
        [
            T("6a9b3c5f1e2d4a8b9c0d1e2f3a4b5c6d7e8f9a0b", 0, "Ubuntu 25.10 Desktop amd64", "Linux", TorrentState.Downloading, 5.9, 0.53, 8.6, 1.1, 48),
            T("dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c", 1, "Big Buck Bunny 4K 60 fps", "Films", TorrentState.Downloading, 10.3, 0.214, 6.1, 0.47, 37, inOrder: true) with { Tags = ["4K", "Blender"] },
            T("1f2e3d4c5b6a79880a1b2c3d4e5f60718293a4b5", 2, "Prelinger Archives: 1950s Industrial Films", "Archive", TorrentState.Downloading, 38.2, 0.07, 2.1, 0.09, 22),
            T("2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d", 3, "NASA Apollo 11 Mission Audio", "Archive", TorrentState.Downloading, 26.0, 0.81, 1.3, 0.3, 15),
            T("3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e", 4, "Fedora Workstation 43 Live x86_64", "Linux", TorrentState.Seeding, 2.4, 1, up: 1.2, peers: 9),
            T("4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f", 5, "Debian 13.2 netinst amd64", "Linux", TorrentState.Seeding, 0.736, 1, up: 0.21, peers: 4),
            T("5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f80", 6, "Linux Mint 22.3 Cinnamon", "Linux", TorrentState.Seeding, 2.9, 1, up: 0.06, peers: 2),
            T("08ada5a7a6183aae1e09d831df6748d566095a10", 7, "Sintel 1080p", "Films", TorrentState.Seeding, 1.1, 1, up: 0.018, peers: 1),
            T("6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091", 8, "Wikipedia in English, November 2026 (Kiwix)", "Archive", TorrentState.Paused, 109, 0.64),
            T("7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2", 9, "Arch Linux 2026.12.01", "Linux", TorrentState.Queued, 1.4, 0),
            T("8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3", 10, "LibreOffice 25.8 for Windows", "Apps", TorrentState.Completed, 0.305, 1),
            T("91a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4", 11, "Tears of Steel 4K", "Films", TorrentState.Error, 6.4, 0.42, error: "Drive E: (Media 2) is not connected"),
        ];
        settings = new Settings
        {
            DownloadFolder = @"D:\Media", ListenPort = 51413, Upnp = true, Utp = true, Dht = true, LocalDiscovery = true,
            AnnounceEveryTier = true, DownloadLimit = (uint)(25 * MiB), AltDownloadLimit = (uint)(2 * MiB), AltUploadLimit = (uint)(500 * KiB),
            AltSchedule = new Schedule
            {
                On = true,
                Spans =
                [
                    new Span { Days = [true, true, true, true, true, false, false], From = 23 * 60, To = 7 * 60 },
                    new Span { Days = [false, false, false, false, false, true, true], From = 60, To = 9 * 60 },
                ],
            },
            Categories = [.. new[] { "Apps", "Archive", "Films", "Linux" }.Select(n => new Category { Name = n })],
            RecentFolders = [@"D:\Media\Films"], ActiveDownloads = 4, SeedRatio = 2,
        };
    }

    public void Shutdown() { }

    public Task<string> Invoke(string command, string argsJson)
    {
        var a = JsonNode.Parse(string.IsNullOrEmpty(argsJson) ? "{}" : argsJson) as JsonObject ?? [];
        lock (gate) return Task.FromResult(Answer(command, a));
    }

    private static string Json<T>(T value) =>
        JsonSerializer.Serialize(value, (System.Text.Json.Serialization.Metadata.JsonTypeInfo<T>)Wire.Default.GetTypeInfo(typeof(T))!);

    private double Seconds => (DateTime.UtcNow - began).TotalSeconds;

    /// <summary>The torrents as they are now: what downloads moves on with the time.</summary>
    private List<TorrentSummary> Now()
    {
        var t = Seconds;
        return [.. torrents.Select(x =>
        {
            if (x.State != TorrentState.Downloading || x.TotalBytes == 0)
                return x with
                {
                    DownloadSpeed = x.State == TorrentState.Downloading ? x.DownloadSpeed : 0,
                    UploadSpeed = x.State == TorrentState.Seeding ? x.UploadSpeed : 0,
                    Pieces = Strip(x),
                };
            var speed = x.DownloadSpeed * (1 + 0.08 * Math.Sin(t / 1.7 + x.Order));
            var progress = Math.Min(x.TotalBytes, x.ProgressBytes + (ulong)(speed * t));
            var moved = x with { DownloadSpeed = (ulong)speed, ProgressBytes = progress, EtaSecs = speed > 0 ? (ulong)((x.TotalBytes - progress) / speed) : null };
            return moved with { Pieces = Strip(moved) };
        })];
    }

    /// <summary>The row's map: 64 stretches, a run from the start for a torrent in order,
    /// scattered for one rarest first.</summary>
    private static byte[] Strip(TorrentSummary x)
    {
        const int n = 64;
        var rng = new Seeded((ulong)(x.Order + 7));
        var f = x.Fraction;
        return [.. Enumerable.Range(0, n).Select(i =>
        {
            if (f >= 1) return (byte)255;
            if (x.InOrder) return (byte)(i < f * n ? 255 : i < f * n + 1 ? 120 : 0);
            return (byte)(rng.Next() < f ? 255 : rng.Next() < 0.05 ? 110 : 0);
        })];
    }

    private List<string> Ids(JsonObject a) => a["ids"] is JsonArray ids ? [.. ids.Select(i => i!.GetValue<string>())] : [];

    private void Each(JsonObject a, Func<TorrentSummary, TorrentSummary> change)
    {
        var ids = Ids(a);
        torrents = [.. torrents.Select(t => ids.Contains(t.Id) ? change(t) : t)];
    }

    private string Answer(string command, JsonObject a)
    {
        switch (command)
        {
            case "snapshot":
            {
                var list = Now();
                var session = new SessionSummary
                {
                    DownloadSpeed = (ulong)list.Sum(t => (double)t.DownloadSpeed),
                    UploadSpeed = (ulong)list.Sum(t => (double)t.UploadSpeed),
                    PeersConnected = (uint)list.Sum(t => t.PeersConnected), ListenPort = 51413, DhtNodes = 1284,
                    DownloadLimit = alt ? settings.AltDownloadLimit : settings.DownloadLimit,
                    UploadLimit = alt ? settings.AltUploadLimit : settings.UploadLimit, AltLimits = alt,
                    OtherDownloadLimit = alt ? settings.DownloadLimit : settings.AltDownloadLimit,
                    OtherUploadLimit = alt ? settings.UploadLimit : settings.AltUploadLimit,
                    ActiveDownloads = 4,
                    KeptOut = settings.Banned.Count + (settings.IpFilter != null ? 2317 : 0),
                };
                return Json(new Snapshot { Torrents = list, Session = session, Categories = settings.Categories, FeedsUnread = 3 });
            }
            case "details":
            {
                var id = a["id"]?.GetValue<string>() ?? "";
                var x = Now().FirstOrDefault(t => t.Id == id) ?? throw new EngineError($"no torrent {id}");
                return Json(Details(x));
            }
            case "pause" or "resume" or "start_now":
                Each(a, t => command == "pause"
                    ? t with { State = t.Fraction >= 1 ? TorrentState.Completed : TorrentState.Paused }
                    : t with
                    {
                        State = t.Fraction >= 1 ? TorrentState.Seeding : TorrentState.Downloading,
                        DownloadSpeed = t.DownloadSpeed == 0 ? 3 * MiB : t.DownloadSpeed,
                        UploadSpeed = t.UploadSpeed == 0 ? 120 * KiB : t.UploadSpeed,
                    });
                return "null";
            case "remove":
            {
                var ids = Ids(a);
                torrents.RemoveAll(t => ids.Contains(t.Id));
                return "null";
            }
            case "set_priority":
            {
                var p = a["priority"]?.GetValue<string>() switch { "high" => Priority.High, "low" => Priority.Low, _ => Priority.Normal };
                Each(a, t => t with { Priority = p });
                return "null";
            }
            case "set_in_order":
                Each(a, t => t with { InOrder = a["in_order"]?.GetValue<bool>() ?? false });
                return "null";
            case "set_tags":
            {
                var add = a["add"] is JsonArray ad ? ad.Select(x => x!.GetValue<string>()).ToList() : [];
                var remove = a["remove"] is JsonArray rm ? rm.Select(x => x!.GetValue<string>()).ToList() : [];
                Each(a, t => t with { Tags = [.. t.Tags.Except(remove).Concat(add.Except(t.Tags))] });
                return "null";
            }
            case "set_category":
                Each(a, t => t with { Category = a["category"]?.GetValue<string>() });
                return "null";
            case "set_alt_limits":
                alt = a["second"]?.GetValue<bool>() ?? false;
                return "null";
            case "get_settings":
                return Json(new SettingsView { Settings = settings });
            case "update_settings":
                // As the engine takes them: what is said is as it is said, the rest stays.
                if (a["settings"] is JsonObject raw && Wire.Node(settings) is JsonObject all)
                {
                    foreach (var (name, value) in raw) all[name] = value?.DeepClone();
                    settings = all.Deserialize(Wire.Default.Settings) ?? settings;
                }
                return "false";
            case "ban" or "unban":
            {
                var said = a["addresses"] is JsonArray list ? list.Select(i => i!.GetValue<string>().Trim()).ToList() : [];
                settings = settings with
                {
                    Banned = command == "ban" ? [.. settings.Banned.Union(said)] : [.. settings.Banned.Except(said)],
                };
                return "null";
            }
            case "read_ip_filter_again":
                return "null";
            case "set_super_seed":
                Each(a, t => t with { SuperSeed = a["on"]?.GetValue<bool>() ?? false });
                return "null";
            case "take_notices":
                return "[]";
            case "incoming":
                return Json(a["items"] is JsonArray items
                    ? items.Select(i => i!.GetValue<string>()).Where(i => i.StartsWith("magnet:", StringComparison.OrdinalIgnoreCase) || i.EndsWith(".torrent", StringComparison.OrdinalIgnoreCase))
                        .Select(i => i.StartsWith("magnet:", StringComparison.OrdinalIgnoreCase) ? Source.Link(i) : Source.FilePath(i)).ToList()
                    : []);
            case "preview":
                return Json(Sintel);
            case "existing_files":
                return "[]";
            case "add":
                if (torrents.All(t => t.Id != Sintel.Id))
                {
                    torrents.Add(torrents[7] with
                    {
                        Id = Sintel.Id, Order = torrents.Count, Name = Sintel.Name, State = TorrentState.Downloading,
                        ProgressBytes = 0, TotalBytes = Sintel.TotalBytes, DownloadSpeed = 9 * MiB, InOrder = true,
                    });
                }
                return Json(new AddOutcome { Id = Sintel.Id });
            case "measure_source":
                return Json(new SourceMeasure { Name = "Sintel", TotalBytes = (ulong)(1.1 * GiB), Files = 11, PieceLength = 1024 * 1024 });
            case "feeds":
                return Json(feeds);
            case "match_rule":
            {
                var rule = (a["rule"] as JsonObject)?.Deserialize(Wire.Default.FeedRule) ?? new FeedRule();
                bool Has(string title, string words) => words.Split('|').Any(group =>
                    group.Split(' ', StringSplitOptions.RemoveEmptyEntries).All(w => title.Contains(w, StringComparison.OrdinalIgnoreCase)));
                return Json(feeds.Feeds.Where(f => rule.Feeds.Count == 0 || rule.Feeds.Contains(f.Url))
                    .SelectMany(f => f.Items.Where(i => rule.Must.Trim().Length > 0 && Has(i.Title, rule.Must) && !(rule.MustNot.Trim().Length > 0 && Has(i.Title, rule.MustNot)))
                        .Select(i => new RuleMatch { Feed = f.Url, Id = i.Id, Title = i.Title, Had = i.Added }))
                    .ToList());
            }
            case "place_of":
                return Json(@"D:\Media");
            case "stream_url":
                return Json("http://127.0.0.1:0/demo");
            default:
                return "null";
        }
    }

    private static readonly FeedsView feeds = DemoFeeds();

    /// <summary>The design's feeds: three of them, ten entries, three rules.</summary>
    private static FeedsView DemoFeeds()
    {
        var now = (ulong)DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        var today = (ulong)new DateTimeOffset(DateTime.Today).ToUnixTimeSeconds();
        FeedItem I(string id, string title, double gib, ulong at, bool read = false, bool added = false) => new()
        {
            Id = id, Title = title, Size = (ulong)(gib * GiB), Published = at, SeenAt = at, Read = read, Added = added,
            Torrent = $"magnet:?xt=urn:btih:{id.PadLeft(40, '0')}", Page = "https://example.org/" + id,
        };
        const string distro = "https://distrowatch.com/news/torrents.xml", archive = "https://archive.org/services/collection-rss.php?collection=feature_films", blender = "https://studio.blender.org/films/feed/";
        return new FeedsView
        {
            Feeds =
            [
                new Feed { Url = distro, Name = "DistroWatch torrents", CheckedAt = now - 240, Items =
                [
                    I("1", "Fedora Workstation 43 Live x86_64", 2.4, today + 9 * 3600 + 720),
                    I("2", "Linux Mint 22.3 Xfce", 2.8, today + 8 * 3600 + 2400),
                    I("4", "Debian 13.2 netinst amd64", 0.736, today - 86400 * 2, read: true, added: true),
                    I("5", "Arch Linux 2026.12.01", 1.4, today - 86400 * 3, read: true, added: true),
                    I("8", "openSUSE Tumbleweed 20261201", 4.4, today - 86400 * 4, read: true),
                    I("10", "Kali Linux 2026.4 Installer", 4.1, today - 86400 * 6, read: true),
                ] },
                new Feed { Url = archive, Name = "Internet Archive: films", CheckedAt = now - 240, Items =
                [
                    I("3", "Night of the Living Dead (1968), 1080p", 3.1, today + 7 * 3600 + 3300),
                    I("7", "His Girl Friday (1940)", 1.6, today - 86400 * 3, read: true),
                ] },
                new Feed { Url = blender, Name = "Blender open movies", CheckedAt = now - 240, Items =
                [
                    I("6", "Sprite Fright, 4K", 6.8, today - 86400 * 2, read: true),
                    I("9", "Charge, 4K", 3.9, today - 86400 * 5, read: true),
                ] },
            ],
            Rules =
            [
                new FeedRule { Name = "Fedora releases", On = true, Must = "fedora workstation x86_64", MustNot = "beta | rc", Feeds = [distro], OncePerEpisode = true, Category = "Linux" },
                new FeedRule { Name = "The Expanse in 1080p", On = true, Must = "expanse 1080p", MustNot = "hdtv | cam", OncePerEpisode = true },
                new FeedRule { Name = "Blender films", On = false, Must = "4k", Feeds = [blender], Category = "Films" },
            ],
            EveryMinutes = 15,
            Auto = true,
        };
    }

    private static readonly Preview Sintel = new()
    {
        Id = "5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4", Name = "Sintel, 4K master", TotalBytes = 5_690_000_000,
        Files =
        [
            new FileEntry { Index = 0, Path = "Sintel 4K/sintel_4096x1744.mkv", Length = 4_939_212_390, Included = true, Kind = MediaKind.Video },
            new FileEntry { Index = 1, Path = "Sintel 4K/sintel_1080p.mkv", Length = 671_088_640, Included = true, Kind = MediaKind.Video },
            new FileEntry { Index = 2, Path = "Sintel 4K/Subtitles/sintel_en.srt", Length = 7_168, Included = true },
            new FileEntry { Index = 3, Path = "Sintel 4K/Subtitles/sintel_ru.srt", Length = 8_192, Included = true },
            new FileEntry { Index = 4, Path = "Sintel 4K/poster_4k.png", Length = 6_501_171, Included = true },
        ],
        OutputFolder = @"D:\Media\Films", PlayFile = 0,
    };

    private static TorrentDetails Details(TorrentSummary x)
    {
        const int n = 414;
        var rng = new Seeded((ulong)(x.Order + 77));
        var have = (int)(x.Fraction * n);
        var pieces = Enumerable.Range(0, n).Select(i =>
        {
            if (x.Fraction >= 1) return (byte)255;
            if (x.InOrder)
            {
                if (i < have) return (byte)255;
                if (i < have + 4) return (byte)128;
                return (byte)(i < have + 40 && rng.Next() < 0.18 ? 255 : 0);
            }
            return (byte)(rng.Next() < x.Fraction ? 255 : x.State == TorrentState.Downloading && rng.Next() < 0.03 ? 128 : 0);
        }).ToArray();
        List<FileEntry> files = x.Name.StartsWith("Big Buck Bunny")
            ?
            [
                new FileEntry { Index = 0, Path = "bbb_sunflower_2160p_60fps.mp4", Length = 10_952_166_605, ProgressBytes = x.ProgressBytes, Included = true, Priority = Priority.High, Kind = MediaKind.Video },
                new FileEntry { Index = 1, Path = "bbb_subtitles_en.srt", Length = 49_152, ProgressBytes = 49_152, Included = true },
                new FileEntry { Index = 2, Path = "making_of_1080p.mp4", Length = 100_663_296, Included = false, Kind = MediaKind.Video },
            ]
            : [new FileEntry { Index = 0, Path = x.Name + ".iso", Length = x.TotalBytes, ProgressBytes = x.ProgressBytes, Included = true }];
        string[] clients = ["qBittorrent 5.1", "Transmission 4.1", "libtorrent 2.0", "BitSpring 0.4"];
        var peers = Enumerable.Range(0, (int)Math.Min(x.PeersConnected, 12)).Select(i => new PeerEntry
        {
            Address = $"203.0.113.{10 + i * 7}:{51000 + i * 13}", Client = clients[i % 4], Connection = i % 3 == 0 ? "utp" : "tcp",
            DownloadedBytes = (ulong)(9_000_000 / (i + 1)), UploadedBytes = (ulong)(1_200_000 / (i + 1)),
        }).ToList();
        var now = (ulong)DateTimeOffset.UtcNow.ToUnixTimeSeconds();
        List<TrackerEntry> trackers =
        [
            new() { Url = "udp://tracker.opentrackr.org:1337/announce", Tier = 0, Status = TrackerStatus.Working, Peers = 50, Seeders = 212, Leechers = 38, Downloaded = 1540, LastAt = now - 240, NextInSecs = 1560 },
            new() { Url = "udp://explodie.org:6969/announce", Tier = 1, Status = TrackerStatus.Working, Peers = 31, Seeders = 140, Leechers = 22, LastAt = now - 600, NextInSecs = 1200 },
            new() { Url = "wss://tracker.webtorrent.dev", Tier = 2, Status = TrackerStatus.Unsupported },
            new() { Url = "http://tracker.example.org/announce", Tier = 3, Status = TrackerStatus.Failed, Message = "connection timed out", LastAt = now - 60, NextInSecs = 300 },
        ];
        List<WebSeedEntry> seeds = x.Name.StartsWith("Big Buck Bunny")
            ? [new() { Url = "https://download.blender.org/demo/movies/BBB/", Status = WebSeedStatus.Working, DownloadedBytes = 412 * MiB }]
            : [];
        return new TorrentDetails
        {
            Summary = x, Files = files, Trackers = trackers, Peers = peers, WebSeeds = seeds, TotalPieces = 2621, PieceLength = 4_194_304,
            Pieces = pieces, PlayFile = files.FirstOrDefault(f => f.Kind == MediaKind.Video && f.Included)?.Index,
        };
    }

    /// <summary>The same numbers every run, so screenshots compare.</summary>
    private struct Seeded(ulong seed)
    {
        private ulong state = seed * 0x9E3779B97F4A7C15UL | 1;

        public double Next()
        {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            return state % 1_000_000 / 1_000_000.0;
        }
    }
}
