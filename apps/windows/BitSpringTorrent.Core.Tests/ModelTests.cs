using Xunit;

namespace BitSpringTorrent.Core.Tests;

/// <summary>The window's model on the stand-in engine: what the window would show.</summary>
public sealed class ModelTests
{
    private sealed class NoShell : IShell
    {
        public string? Revealed, Played;
        public void Reveal(string path) => Revealed = path;
        public void Play(string address, string? player) => Played = address;
        public void Open(string path) { }
        public void Copy(string text) { }
    }

    private static readonly Strings En = new(Repo.Locales, "en");

    private static async Task<(AppModel, NoShell)> Started()
    {
        var shell = new NoShell();
        var model = new AppModel(new DemoBackend(), En, shell);
        await model.Refresh();
        return (model, shell);
    }

    [Fact]
    public async Task The_list_its_filters_and_the_first_torrent_in_the_inspector()
    {
        var (m, _) = await Started();
        Assert.Equal(12, m.Rows.Count);
        Assert.Equal(4, m.FilterItems.Single(f => f.Filter == Filter.Downloading).Count - 1); // the queued one is a download too
        Assert.Equal(1, m.FilterItems.Single(f => f.Filter == Filter.Error).Count);
        Assert.Equal("Ubuntu 25.10 Desktop amd64", m.Inspector.Title);
        Assert.True(m.Inspector.Shown);
        var error = m.Rows.Single(r => r.IsError);
        Assert.Equal("Drive E: (Media 2) is not connected", error.Problem);
        Assert.Equal(TorrentRow.Cells, m.Rows[0].Pieces.Fill.Length);
        Assert.Contains("MiB/s", m.Session.DownUnit);
        Assert.Equal("Port 51413", m.Session.Port);
    }

    [Fact]
    public async Task A_film_in_order_says_how_much_can_be_watched()
    {
        var (m, _) = await Started();
        m.Focus = "dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c";
        await m.Refresh();
        var i = m.Inspector;
        Assert.Equal("Big Buck Bunny 4K 60 fps", i.Title);
        Assert.Equal("Downloading in order", i.StateWords);
        Assert.True(i.CanWatch);
        Assert.Contains("can be watched now", i.Promise);
        Assert.Equal(3, i.FileRows.Count);
        Assert.True(i.FileRows[2].Skipped);
        Assert.Equal(3, i.FileRows[0].Level);
        Assert.Equal(InspectorPanel.Columns * InspectorPanel.Rows, i.Mosaic.Fill.Length);
        Assert.Equal(@"Media \ Films", i.Folder);
    }

    [Fact]
    public async Task Filters_search_and_category_narrow_the_rows_in_place()
    {
        var (m, _) = await Started();
        m.Search = "linux";
        Assert.Equal(["Linux Mint 22.3 Cinnamon", "Arch Linux 2026.12.01"], m.Rows.Select(r => r.Name));
        m.Search = "";
        // A row that stays is the same row, changed in place.
        var ubuntu = m.Rows[0];
        m.Category = "Linux";
        Assert.Equal(5, m.Rows.Count);
        Assert.Same(ubuntu, m.Rows[0]);
        m.Filter = Filter.Seeding;
        Assert.Equal(3, m.Rows.Count);
        Assert.True(m.FilterItems.Single(f => f.Filter == Filter.Seeding).Chosen);
        m.Search = "no such torrent";
        Assert.True(m.NoMatch);
    }

    [Fact]
    public async Task Pausing_and_playing_go_through_the_engine()
    {
        var (m, shell) = await Started();
        var id = m.Rows[0].Id;
        m.Pause([id]);
        await Task.Delay(50);
        await m.Refresh();
        Assert.Equal(TorrentState.Paused, m.Rows.Single(r => r.Id == id).State);
        m.Play("dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c", 0);
        await Task.Delay(50);
        Assert.Equal("http://127.0.0.1:0/demo", shell.Played);
    }

    /// <summary>The stand-in, with what was said to it kept.</summary>
    private sealed class Heard : IBackend
    {
        private readonly DemoBackend demo = new();
        private readonly List<(string Command, string Args)> said = [];

        public Task<string> Invoke(string command, string argsJson)
        {
            lock (said) said.Add((command, argsJson));
            return demo.Invoke(command, argsJson);
        }

        /// <summary>The settings each save named, by the engine's names for them.</summary>
        public List<List<string>> Saved()
        {
            lock (said)
                return [.. said.Where(c => c.Command == "update_settings")
                    .Select(c => System.Text.Json.Nodes.JsonNode.Parse(c.Args)!["settings"]!.AsObject().Select(f => f.Key).Order().ToList())];
        }

        public void Shutdown() { }
    }

    [Fact]
    public async Task A_change_of_the_settings_says_what_changed_and_no_more()
    {
        var heard = new Heard();
        var m = new AppModel(heard, En, new NoShell());
        await m.LoadSettings();
        m.Change(s => s with { Encryption = "required" });
        m.Change(s => s with { Slow = new Slow { Download = 4096 }, ActiveUploads = 3 });
        // Set to what it is already, nothing is said at all.
        m.Change(s => s with { Encryption = "required" });
        m.Change(s => s with { SeededThen = "super_seed", Preallocate = true, IpFilter = "/lists/level1.p2p" });
        m.Change(s => s with { Slow = null });
        // After the saves asked for: what is shown is what the engine came to have.
        await m.LoadSettings();
        Assert.Equal([["encryption"], ["active_uploads", "slow"], ["ip_filter", "preallocate", "seeded_then"], ["slow"]], heard.Saved());
        var now = m.Settings!;
        Assert.Equal(("required", 3, "super_seed", true, "/lists/level1.p2p"), (now.Encryption, now.ActiveUploads, now.SeededThen, now.Preallocate, now.IpFilter));
        Assert.Null(now.Slow);
        // What was not touched is as it was.
        Assert.Equal(@"D:\Media", now.DownloadFolder);
    }

    [Fact]
    public async Task Addresses_are_kept_out_by_hand_and_what_has_everything_shows_a_piece_at_a_time()
    {
        var (m, _) = await Started();
        await m.LoadSettings();
        m.Ban([" 10.0.0.0/8 ", "192.0.2.7", " "]);
        for (var i = 0; i < 100 && m.Settings!.Banned.Count < 2; i++) await Task.Delay(20);
        Assert.Equal(["10.0.0.0/8", "192.0.2.7"], m.Settings!.Banned);
        await m.Refresh();
        Assert.Equal(2, m.KeptOut.Ranges);
        m.Unban(["192.0.2.7"]);
        for (var i = 0; i < 100 && m.Settings!.Banned.Count > 1; i++) await Task.Delay(20);
        Assert.Equal(["10.0.0.0/8"], m.Settings!.Banned);

        var whole = m.Torrents.First(t => t.State == TorrentState.Seeding);
        Assert.True(whole.HasEverything);
        Assert.False(whole.SuperSeed);
        Assert.False(m.Torrents.First(t => t.State == TorrentState.Downloading).HasEverything);
        m.SetSuperSeed([whole.Id], true);
        for (var i = 0; i < 100 && !m.Torrents.Single(t => t.Id == whole.Id).SuperSeed; i++) await Task.Delay(20);
        Assert.True(m.Torrents.Single(t => t.Id == whole.Id).SuperSeed);
    }
}

/// <summary>The add dialog's work on the stand-in engine.</summary>
public sealed class AddFlowTests
{
    private sealed class NoShell : IShell
    {
        public string? Played;
        public void Reveal(string path) { }
        public void Play(string address, string? player) => Played = address;
        public void Open(string path) { }
        public void Copy(string text) { }
    }

    [Fact]
    public async Task A_link_is_looked_at_its_files_chosen_and_it_is_added()
    {
        var shell = new NoShell();
        var m = new AppModel(new DemoBackend(), new Strings(Repo.Locales, "en"), shell);
        await m.Refresh();
        var flow = new AddFlow(m) { Link = "  magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4  " };
        Assert.True(flow.CanContinue);
        await flow.LookAtLink();
        Assert.True(flow.Ready);
        Assert.Equal("Sintel, 4K master", flow.Title);
        // The tree: the torrent's folder, its films, and its subtitles' folder.
        Assert.Equal(["Sintel 4K", "sintel_4096x1744.mkv", "sintel_1080p.mkv", "Subtitles", "sintel_en.srt", "sintel_ru.srt", "poster_4k.png"], flow.Lines.Select(l => l.Name));
        Assert.True(flow.InOrder);
        var full = flow.ChosenBytes;
        var second = flow.Lines.Single(l => l.Name == "sintel_1080p.mkv");
        flow.Choose(second, false);
        Assert.Null(flow.Lines[0].Chosen);
        Assert.True(flow.ChosenBytes < full);
        flow.Toggle(flow.Lines.Single(l => l.Name == "Subtitles"));
        Assert.DoesNotContain(flow.Lines, l => l.Name == "sintel_en.srt");
        flow.SetPriority(flow.Lines.Single(l => l.Name == "sintel_4096x1744.mkv"), Priority.High);
        Assert.True(await flow.Commit(watch: true));
        Assert.Equal("5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4", m.Focus);
        Assert.Equal("http://127.0.0.1:0/demo", shell.Played);
    }

    /// <summary>The stand-in, as an engine told to leave pictures out unless they are asked
    /// for: the poster comes not chosen. What it is told to add is kept.</summary>
    private sealed class Picky : IBackend
    {
        private readonly DemoBackend demo = new();
        public System.Text.Json.Nodes.JsonNode? OnlyFiles = "nothing added";
        public async Task<string> Invoke(string command, string argsJson)
        {
            var answer = await demo.Invoke(command, argsJson);
            if (command == "add") OnlyFiles = System.Text.Json.Nodes.JsonNode.Parse(argsJson)!["options"]!["only_files"]?.DeepClone();
            if (command != "preview") return answer;
            var preview = System.Text.Json.Nodes.JsonNode.Parse(answer)!;
            preview["files"]![4]!["included"] = false;
            return preview.ToJsonString();
        }
        public void Shutdown() { }
    }

    [Fact]
    public async Task What_the_engine_leaves_out_by_its_name_comes_unticked_and_is_asked_for_by_name_when_ticked()
    {
        var engine = new Picky();
        var m = new AppModel(engine, new Strings(Repo.Locales, "en"), new NoShell());
        await m.Refresh();
        var flow = new AddFlow(m) { Link = "magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4" };
        await flow.LookAtLink();
        var poster = flow.Lines.Single(l => l.Name == "poster_4k.png");
        Assert.False(poster.Chosen);
        Assert.True(flow.Lines.Single(l => l.Name == "sintel_1080p.mkv").Chosen);
        Assert.True(await flow.Commit());
        Assert.Equal("[0,1,2,3]", engine.OnlyFiles?.ToJsonString());

        // Ticked, every file is chosen: said one by one all the same, for an engine that is
        // told nothing of the files leaves the poster out again.
        flow = new AddFlow(m) { Link = "magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4" };
        await flow.LookAtLink();
        flow.Choose(flow.Lines.Single(l => l.Name == "poster_4k.png"), true);
        Assert.True(await flow.Commit());
        Assert.Equal("[0,1,2,3,4]", engine.OnlyFiles?.ToJsonString());
    }

    [Fact]
    public void Trackers_are_asked_as_all_else_or_from_here_or_through_a_proxy_of_their_own()
    {
        Assert.Equal("same", Format.TrackersVia(null));
        Assert.Equal("same", Format.TrackersVia("  "));
        Assert.Equal("direct", Format.TrackersVia(" direct "));
        Assert.Equal("own", Format.TrackersVia("socks5://127.0.0.1:1080"));

        Assert.Null(Format.ProxyTrackers("same", "http://proxy.example:8080", "direct"));
        Assert.Equal("direct", Format.ProxyTrackers("direct", "", null));
        Assert.Equal("http://proxy.example:8080", Format.ProxyTrackers("own", " http://proxy.example:8080 ", "direct"));
        // Their own proxy chosen and no address typed yet: as it was.
        Assert.Equal("direct", Format.ProxyTrackers("own", " ", "direct"));
        Assert.Null(Format.ProxyTrackers("own", "", null));
    }

    [Fact]
    public void Lines_typed_one_under_another_are_a_list()
    {
        Assert.Equal(["*.lnk", "Thumbs.db"], Format.Lines("  *.lnk \r\n\r\n Thumbs.db\n\n"));
        Assert.Equal([], Format.Lines(" \r \n"));
        // The tiers of trackers: one empty line between two stays, and none at the ends.
        Assert.Equal(["udp://a.example:1/announce", "http://b.example/announce", "", "udp://c.example:2/announce"],
            Format.Lines("\rudp://a.example:1/announce\rhttp://b.example/announce\r\r\r udp://c.example:2/announce \r\r", kept: true));
    }

    /// <summary>The stand-in, with files of the torrent's names in every folder but its own.</summary>
    private sealed class Crowded : IBackend
    {
        private readonly DemoBackend demo = new();
        public Task<string> Invoke(string command, string argsJson) =>
            command != "existing_files" ? demo.Invoke(command, argsJson)
            : Task.FromResult(argsJson.Contains("\"folder\":null") ? "[]" : "[0,1]");
        public void Shutdown() { }
    }

    [Fact]
    public async Task Taking_the_files_found_in_one_folder_is_not_taking_another_folders()
    {
        var m = new AppModel(new Crowded(), new Strings(Repo.Locales, "en"), new NoShell());
        await m.Refresh();
        var flow = new AddFlow(m) { Link = "magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4" };
        await flow.LookAtLink();
        flow.Folder = @"D:\One";
        await Task.Delay(50);
        Assert.True(flow.HasExisting);
        Assert.False(flow.CanAdd);
        flow.OverExisting = true;
        Assert.True(flow.CanAdd);
        flow.Folder = @"D:\Two";
        await Task.Delay(50);
        Assert.False(flow.OverExisting);
        Assert.False(flow.CanAdd);
    }

    [Fact]
    public async Task A_folder_left_out_takes_its_folders_with_it_and_watch_follows_the_choice()
    {
        var m = new AppModel(new DemoBackend(), new Strings(Repo.Locales, "en"), new NoShell());
        await m.Refresh();
        var flow = new AddFlow(m) { Link = "magnet:?xt=urn:btih:5e1f1e4a0f2d4c3b8a7e6d5c4b3a291807f6e5d4" };
        await flow.LookAtLink();
        flow.Choose(flow.Lines[0], false);
        Assert.False(flow.Lines.Single(l => l.Name == "Subtitles").Chosen);
        Assert.False(flow.CanWatch);
        // The engine's pick left out, the other film chosen: that one is watched.
        var other = flow.Lines.Single(l => l.Name == "sintel_1080p.mkv");
        flow.Choose(other, true);
        Assert.Equal(other.Index, flow.Film);
    }

    [Fact]
    public void Paths_are_read_as_the_engine_reads_them()
    {
        string[] paths = ["Show/Season 1/E10.mkv", "Show/extras/b.mkv", "Show/Season 1/e2.mkv", "Show/a.mkv"];
        Assert.Equal(["Show/a.mkv", "Show/extras/b.mkv", "Show/Season 1/e2.mkv", "Show/Season 1/E10.mkv"],
            paths.OrderBy(p => p, ReadingOrder.Instance));
    }
}

/// <summary>The feeds and their rules on the stand-in engine.</summary>
public sealed class FeedsTests
{
    private sealed class NoShell : IShell
    {
        public void Reveal(string path) { }
        public void Play(string address, string? player) { }
        public void Open(string path) { }
        public void Copy(string text) { }
    }

    [Fact]
    public async Task Feeds_their_entries_newest_first_and_what_a_rule_would_take()
    {
        var m = new AppModel(new DemoBackend(), new Strings(Repo.Locales, "en"), new NoShell());
        var f = new Feeds(m);
        await f.Load();
        Assert.Equal(["All feeds", "DistroWatch torrents", "Internet Archive: films", "Blender open movies"], f.Lines.Select(l => l.Name));
        Assert.Equal("3 new", f.Lines[0].Unread);
        Assert.Equal(10, f.Entries.Count);
        Assert.Equal("Fedora Workstation 43 Live x86_64", f.Entries[0].Title);
        Assert.True(f.Entries[0].New);
        await Task.Delay(50);
        Assert.Equal("The rule “Fedora releases” would take it.", f.Taker);
        f.Chosen = "https://studio.blender.org/films/feed/";
        Assert.Equal(2, f.Entries.Count);
        f.Chosen = "";
        f.Search = "linux";
        Assert.All(f.Entries, e => Assert.Contains("linux", e.Title, StringComparison.OrdinalIgnoreCase));
        f.Edit("Fedora releases");
        await f.Match();
        Assert.Single(f.Matches);
        Assert.Equal("1 match", f.MatchCount);
        f.Change(r => r with { Must = "linux" });
        await f.Match();
        Assert.True(f.Matches.Count > 1);
    }

    [Fact]
    public async Task A_tracker_says_how_many_fetched_the_torrent_whole()
    {
        var en = new Strings(Repo.Locales, "en");
        // As the engine's names go: through the door's JSON, from the stand-in.
        var demo = new DemoBackend();
        var first = (await demo.Call<Snapshot>("snapshot")).Torrents[0];
        var details = await demo.Call<TorrentDetails>("details", Wire.Args(("id", first.Id)));
        Assert.Contains(details.Trackers, tr => tr.Downloaded == 1540);
        Assert.Contains(details.Trackers, tr => tr.Downloaded == null);

        var asked = new TrackerEntry { Seeders = 212, Leechers = 38, Downloaded = 1540 };
        Assert.Equal("212 / 38 · Completed: 1540", InspectorPanel.Swarm(asked, en));
        Assert.Equal("212 / 38", InspectorPanel.Swarm(asked with { Downloaded = null }, en));
        Assert.Equal("Completed: 7", InspectorPanel.Swarm(new TrackerEntry { Downloaded = 7 }, en));
        Assert.Equal("", InspectorPanel.Swarm(new TrackerEntry(), en));
        Assert.Equal("212 / 38 · Скачали: 1540", InspectorPanel.Swarm(asked, new Strings(Repo.Locales, "ru")));
    }
}
