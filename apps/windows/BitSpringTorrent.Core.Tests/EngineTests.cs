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
