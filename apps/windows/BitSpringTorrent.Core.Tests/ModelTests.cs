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
}
