using Xunit;

namespace BitSpringTorrent.Core.Tests;

/// <summary>The engine, started once for these tests on a scratch state of their own.</summary>
public sealed class EngineFixture : IDisposable
{
    public readonly RustBackend Backend;
    public readonly string State;

    public EngineFixture()
    {
        var library = Repo.EngineLibrary()
            ?? throw new InvalidOperationException("No engine library: build it first (crates/door/build.sh --debug --host-only on a Mac, cargo build -p torrent-door on Windows).");
        Environment.SetEnvironmentVariable("BITSPRING_TORRENT_LIBRARY", library);
        State = Path.Combine(Path.GetTempPath(), "bst-core-tests-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(State);
        Backend = RustBackend.Start(State, Path.Combine(State, "downloads"));
    }

    public void Dispose()
    {
        Backend.Shutdown();
        try { Directory.Delete(State, true); } catch (IOException) { }
    }
}

[CollectionDefinition("engine")]
public sealed class EngineCollection : ICollectionFixture<EngineFixture>;

[Collection("engine")]
public sealed class EngineTests(EngineFixture engine)
{
    private readonly IBackend e = engine.Backend;

    [Fact]
    public async Task A_snapshot_of_an_empty_list()
    {
        var snap = await e.Call<Snapshot>("snapshot");
        Assert.Empty(snap.Torrents);
        Assert.NotNull(snap.Session);
    }

    [Fact]
    public async Task Settings_go_and_come_back_as_they_were()
    {
        var view = await e.Call<SettingsView>("get_settings");
        Assert.Equal(Path.Combine(engine.State, "downloads"), view.Settings.DownloadFolder);
        var changed = view.Settings with
        {
            DownloadLimit = 3 * 1024 * 1024,
            AltSchedule = new Schedule { On = true, Spans = [new Span { Days = [true, true, true, true, true, false, false], From = 23 * 60, To = 7 * 60 }] },
        };
        await e.Call<bool>("update_settings", Wire.Args(("settings", Wire.Node(changed))));
        var again = (await e.Call<SettingsView>("get_settings")).Settings;
        Assert.Equal(3u * 1024 * 1024, again.DownloadLimit);
        Assert.True(again.AltSchedule.On);
        Assert.Equal(23 * 60, again.AltSchedule.Spans.Single().From);
        // Categories are not changed here: they have commands of their own (save_category).
        Assert.Null(again.UploadLimit);
    }

    [Fact]
    public async Task A_strangers_link_loses_its_local_trackers()
    {
        var magnet = "magnet:?xt=urn:btih:08ada5a7a6183aae1e09d831df6748d566095a10&dn=Sintel&tr=http%3A%2F%2F127.0.0.1%3A8080%2F&tr=udp%3A%2F%2Ftracker.example%3A1337";
        var opened = await e.Call<List<Source>>("incoming", Wire.Args(
            // A file on another machine is not opened: on Windows it would be read from the share.
            ("items", Wire.List([magnet, "--verbose", "file://remote-host/share/a.torrent", "film.torrent"])),
            ("folder", "/home/me")));
        Assert.Equal(2, opened.Count);
        Assert.Equal("link", opened[0].Kind);
        Assert.DoesNotContain("127.0.0.1", opened[0].Value);
        Assert.Contains("tracker.example", Uri.UnescapeDataString(opened[0].Value));
        Assert.Equal("path", opened[1].Kind);
        Assert.EndsWith("film.torrent", opened[1].Value);
    }

    private sealed class NoShell : IShell
    {
        public void Reveal(string path) { }
        public void Play(string address, string? player) { }
        public void Open(string path) { }
        public void Copy(string text) { }
    }

    [Fact]
    public async Task What_the_engine_learned_of_late_is_set_from_the_window_and_read_back()
    {
        var m = new AppModel(e, new Strings(Repo.Locales, "en"), new NoShell());
        await m.LoadSettings();
        var before = m.Settings!;
        Assert.Equal(("preferred", "stop", false, false), (before.Encryption, before.SeededThen, before.Anonymous, before.Preallocate));

        // Each by itself, as the cards of the settings page change them.
        m.Change(s => s with { Encryption = "required" });
        m.Change(s => s with { Anonymous = true });
        m.Change(s => s with { Connections = 300 });
        m.Change(s => s with { UploadSlots = 6 });
        m.Change(s => s with { ActiveUploads = 3 });
        m.Change(s => s with { ActiveTorrents = 8 });
        m.Change(s => s with { Slow = new Slow() });
        m.Change(s => s with { Slow = s.Slow! with { Download = 5 * 1024, Secs = 90 } });
        m.Change(s => s with { SeedIdleMinutes = 45 });
        m.Change(s => s with { SeededThen = "super_seed" });
        m.Change(s => s with { Preallocate = true });
        m.Change(s => s with { MarkUnfinished = true });
        m.Change(s => s with { ProxyTrackers = "direct" });
        m.Change(s => s with { ProxyTrackers = "socks5h://name:word@127.0.0.1:1080" });
        m.Change(s => s with { UploadSlotsAll = 20 });
        m.Change(s => s with { Dscp = 8 });
        m.Change(s => s with { TrackersForNew = ["udp://one.example:6969/announce", "", "http://two.example/announce"] });
        m.Change(s => s with { SkippedNames = ["*.lnk", "Thumbs.db"] });
        await m.LoadSettings();
        var now = (await e.Call<SettingsView>("get_settings")).Settings;
        Assert.Equal(("required", true, 300, 6), (now.Encryption, now.Anonymous, now.Connections, now.UploadSlots));
        Assert.Equal((3, 8, 45u, "super_seed", true), (now.ActiveUploads, now.ActiveTorrents, now.SeedIdleMinutes, now.SeededThen, now.Preallocate));
        Assert.Equal(new Slow { Download = 5 * 1024, Upload = 2 * 1024, Secs = 90 }, now.Slow);
        Assert.Equal((20, 8), (now.UploadSlotsAll, now.Dscp));
        Assert.True(now.MarkUnfinished);
        Assert.Equal("socks5h://name:word@127.0.0.1:1080", now.ProxyTrackers);
        Assert.Equal(["udp://one.example:6969/announce", "", "http://two.example/announce"], now.TrackersForNew);
        Assert.Equal(["*.lnk", "Thumbs.db"], now.SkippedNames);
        // What the window shows is what the engine has, and those of the network wait for a restart.
        Assert.True(Wire.Same(now, m.Settings!));
        Assert.True(m.RestartPending);

        // Kept out by hand, and let in again; one that is no address is turned down and said.
        m.Ban(["10.1.0.0/16", "192.0.2.7"]);
        await Until(() => m.Settings!.Banned.Count == 2);
        Assert.Equal(["10.1.0.0/16", "192.0.2.7"], m.Settings!.Banned);
        await m.Refresh();
        Assert.Equal(2, m.KeptOut.Ranges);
        m.Unban(["192.0.2.7"]);
        await Until(() => m.Settings!.Banned.Count == 1);
        m.Ban(["not an address"]);
        await Until(() => m.HasToast);
        Assert.Contains("not an address", m.Toast);
        Assert.Equal(["10.1.0.0/16"], m.Settings!.Banned);

        // A list somebody else keeps: two ranges and a line that is neither.
        var list = Path.Combine(engine.State, "list.p2p");
        await File.WriteAllTextAsync(list, "Somebody:198.51.100.0-198.51.100.255\n203.0.113.0/24\nnobody at all\n");
        m.Change(s => s with { IpFilter = list });
        await m.LoadSettings();
        await m.Refresh();
        Assert.Equal(new KeptOut(3, null, 1), m.KeptOut);
        // Replaced by a newer, it is read again when that is asked.
        await File.WriteAllTextAsync(list, "198.51.100.0/24\n");
        m.ReadIpFilterAgain();
        await Until(async () => { await m.Refresh(); return m.KeptOut.Ranges == 2; });
        Assert.Equal(new KeptOut(2, null, 0), m.KeptOut);
        // One that is not there keeps nobody out, and why is said.
        m.Change(s => s with { IpFilter = Path.Combine(engine.State, "no-such-list.p2p") });
        await m.LoadSettings();
        await m.Refresh();
        Assert.NotNull(m.KeptOut.Failed);
        Assert.Equal(1, m.KeptOut.Ranges);

        // As it was, for the tests that share the engine.
        m.Unban(["10.1.0.0/16"]);
        await Until(() => m.Settings!.Banned.Count == 0);
        m.Change(s => before with { Categories = s.Categories, RecentFolders = s.RecentFolders });
        await m.LoadSettings();
        Assert.Equal(("preferred", "stop", null, null), (m.Settings!.Encryption, m.Settings.SeededThen, m.Settings.IpFilter, m.Settings.Slow));
        Assert.Equal((null, null, 0, 0), (m.Settings.UploadSlotsAll, m.Settings.Dscp, m.Settings.TrackersForNew.Count, m.Settings.SkippedNames.Count));
        Assert.False(m.Settings.MarkUnfinished);
        Assert.Null(m.Settings.ProxyTrackers);
        Assert.False(m.RestartPending);
    }

    private static Task Until(Func<bool> done) => Until(() => Task.FromResult(done()));

    private static async Task Until(Func<Task<bool>> done)
    {
        for (var i = 0; i < 100 && !await done(); i++) await Task.Delay(50);
    }

    [Fact]
    public async Task A_torrent_is_made_of_a_folder()
    {
        var folder = Path.Combine(engine.State, "to-share", "Things");
        Directory.CreateDirectory(folder);
        await File.WriteAllBytesAsync(Path.Combine(folder, "a.bin"), new byte[300_000]);
        await File.WriteAllTextAsync(Path.Combine(folder, "b.txt"), "hello");
        var flow = new CreateFlow(new AppModel(e, new Strings(Repo.Locales, "en"), new NoShell())) { Seed = false, Trackers = "udp://tracker.example:1337/announce" };
        await flow.Measure(folder);
        Assert.False(flow.HasError, flow.Error);
        Assert.Equal("Things", flow.Measured!.Name);
        Assert.Contains("2 files", flow.MeasuredText);
        var file = Path.Combine(engine.State, "Things.torrent");
        var made = await flow.Make(file);
        Assert.NotNull(made);
        Assert.True(File.Exists(file));
        Assert.Equal(2, made!.Files);
        Assert.StartsWith("magnet:?xt=urn:btih:", made.Magnet);
        Assert.False(made.Seeding);
    }

    [Fact]
    public async Task An_error_says_what_went_wrong()
    {
        var error = await Assert.ThrowsAsync<EngineError>(() => e.Call<TorrentDetails>("details", Wire.Args(("id", "0000000000000000000000000000000000000000"))));
        Assert.False(string.IsNullOrWhiteSpace(error.Message));
        Assert.DoesNotContain("\"", error.Message[..1]);
        await Assert.ThrowsAsync<EngineError>(() => e.Send("no_such_thing"));
        // Nothing is opened of a torrent that is not there.
        await Assert.ThrowsAsync<EngineError>(() => e.Call<string>("open_place", Wire.Args(("id", "0000000000000000000000000000000000000000"), ("path", "a.mkv"))));
    }
}
