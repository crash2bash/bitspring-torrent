using System.Collections.ObjectModel;

namespace BitSpringTorrent.Core;

/// <summary>A line of the feeds' side panel: all feeds, or one, with what is new in it.</summary>
public sealed class FeedLine(string url) : Observable
{
    /// <summary>The feed's address; empty for all feeds.</summary>
    public string Url { get; } = url;
    private string name = "", unread = "", error = "";
    public string Name { get => name; set => Set(ref name, value); }
    public string Unread { get => unread; set => Set(ref unread, value); }
    public string Error { get => error; set { if (Set(ref error, value)) Changed(nameof(Failed)); } }
    public bool Failed => Error.Length > 0;
}

/// <summary>An entry of a feed in the list.</summary>
public sealed class EntryRow(string feed, string id) : Observable
{
    public string Feed { get; } = feed;
    public string Id { get; } = id;
    public FeedItem Item { get; private set; } = new();
    private string title = "", feedName = "", size = "", when = "";
    private bool read, added;
    public string Title { get => title; private set => Set(ref title, value); }
    public string FeedName { get => feedName; private set => Set(ref feedName, value); }
    public string Size { get => size; private set => Set(ref size, value); }
    public string When { get => when; private set => Set(ref when, value); }
    public bool Read { get => read; private set { if (Set(ref read, value)) Changed(nameof(New)); } }
    public bool New => !Read;
    public bool Added { get => added; private set { if (Set(ref added, value)) Changed(nameof(NotAdded)); } }
    public bool NotAdded => !Added;

    public void Update(FeedItem i, string feedName, Strings s)
    {
        Item = i;
        Title = i.Title;
        FeedName = feedName;
        Size = i.Size is { } n ? Format.Size(n, s) : "";
        When = Feeds.When(i.Published ?? i.SeenAt, s);
        Read = i.Read;
        Added = i.Added;
    }
}

/// <summary>A rule in the rules' list.</summary>
public sealed class RuleLine(string name) : Observable
{
    public string Name { get; } = name;
    private bool on;
    public bool On { get => on; set { if (Set(ref on, value)) Changed(nameof(Off)); } }
    public bool Off => !On;
}

/// <summary>The feeds' tab and the rules' page, over the engine's feeds: as the web interface's
/// FeedView and RulesDialog.</summary>
public sealed class Feeds : Observable
{
    private readonly AppModel model;
    private Strings S => model.S;

    public Feeds(AppModel model)
    {
        this.model = model;
        Lines.Add(new FeedLine("") { Name = S.T("feeds.all") });
    }

    public FeedsView View { get; private set; } = new();
    public ObservableCollection<FeedLine> Lines { get; } = [];
    public ObservableCollection<EntryRow> Entries { get; } = [];
    public ObservableCollection<RuleLine> Rules { get; } = [];
    public ObservableCollection<RuleMatch> Matches { get; } = [];

    private string chosen = "";
    /// <summary>The feed shown, by address; empty for all.</summary>
    public string Chosen { get => chosen; set { if (Set(ref chosen, value ?? "")) Show(); } }

    private string search = "";
    public string Search { get => search; set { if (Set(ref search, value ?? "")) Show(); } }

    private EntryRow? entry;
    /// <summary>The entry in the side card.</summary>
    public EntryRow? Entry { get => entry; set { if (Set(ref entry, value)) { Changed(nameof(HasEntry)); _ = WhichRule(); } } }
    public bool HasEntry => Entry != null;

    private string taker = "", status = "", empty = "";
    /// <summary>"The rule “Fedora releases” would take it."</summary>
    public string Taker { get => taker; private set => Set(ref taker, value); }
    /// <summary>"3 feeds · asked 4 min ago".</summary>
    public string Status { get => status; private set => Set(ref status, value); }
    /// <summary>What the list says when it has nothing.</summary>
    public string Empty { get => empty; private set { if (Set(ref empty, value)) Changed(nameof(IsEmpty)); } }
    public bool IsEmpty => Empty.Length > 0;

    public int Unread => View.Feeds.Sum(f => f.Items.Count(i => !i.Read));

    private sealed record Side(string Url, string Name, int Count, string? Error);

    // --- Asking the engine ------------------------------------------------------------------

    public async Task Load()
    {
        try { View = await model.Backend.Call<FeedsView>("feeds"); }
        catch (EngineError e) { model.Say(e); return; }
        Changed(nameof(Unread));
        List<Side> lines = [new("", S.T("feeds.all"), Unread, null), .. View.Feeds.Select(f => new Side(f.Url, f.Name, f.Items.Count(i => !i.Read), f.Error))];
        InspectorPanel.Sync(Lines, lines, l => l.Url, (row, l) => row.Url == l.Url, l => new FeedLine(l.Url), (row, l) =>
        {
            row.Name = l.Name;
            row.Unread = l.Count == 0 ? "" : row.Url.Length == 0 ? S.Plural("feeds.unread", l.Count) : l.Count.ToString();
            row.Error = l.Error ?? "";
        });
        InspectorPanel.Sync(Rules, View.Rules, r => r.Name, (row, r) => row.Name == r.Name, r => new RuleLine(r.Name), (row, r) => row.On = r.On);
        var asked = View.Feeds.Select(f => f.CheckedAt ?? 0).DefaultIfEmpty(0UL).Max();
        Status = View.Feeds.Count == 0 ? "" : string.Join(" · ", new[]
        {
            S.Plural("feeds.count", View.Feeds.Count),
            View.Checking.Count > 0 ? S.T("feeds.checking") : asked > 0 ? S.T("feeds.checked", ("when", When(asked, S))) : "",
        }.Where(p => p.Length > 0));
        Show();
    }

    private void Show()
    {
        var words = Search.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        var items = View.Feeds
            .Where(f => Chosen.Length == 0 || f.Url == Chosen)
            .SelectMany(f => f.Items.Select(i => (Feed: f, Item: i)))
            .Where(x => words.All(w => x.Item.Title.Contains(w, StringComparison.OrdinalIgnoreCase)))
            .OrderByDescending(x => x.Item.Published ?? x.Item.SeenAt)
            .ToList();
        InspectorPanel.Sync(Entries, items, x => x.Feed.Url + "\n" + x.Item.Id,
            (row, x) => row.Feed == x.Feed.Url && row.Id == x.Item.Id, x => new EntryRow(x.Feed.Url, x.Item.Id), (row, x) => row.Update(x.Item, x.Feed.Name, S));
        Empty = View.Feeds.Count == 0 ? S.T("feeds.none")
            : items.Count > 0 ? ""
            : words.Length > 0 ? S.T("feeds.noMatch")
            : View.Feeds.FirstOrDefault(f => f.Url == Chosen) is { Error: not null } ? S.T("feeds.emptyError")
            : S.T("feeds.empty");
        if (Entry != null && !Entries.Contains(Entry)) Entry = Entries.FirstOrDefault();
        Entry ??= Entries.FirstOrDefault();
    }

    /// <summary>"09:12" today, "Dec 3" before.</summary>
    public static string When(ulong at, Strings s)
    {
        var t = DateTimeOffset.FromUnixTimeSeconds((long)at).ToLocalTime();
        return t.Date == DateTime.Today ? t.ToString("HH:mm", s.Culture) : t.ToString("MMM d", s.Culture);
    }

    private int lookups;

    private async Task WhichRule()
    {
        // Only the lookup for the entry picked last speaks: a slower one for the entry before
        // never names its rule under this one.
        var lookup = ++lookups;
        Taker = "";
        if (Entry is not { } e) return;
        foreach (var rule in View.Rules.Where(r => r.On))
        {
            try
            {
                var m = await model.Backend.Call<List<RuleMatch>>("match_rule", Wire.Args(("rule", Wire.Node(rule))));
                if (lookup != lookups) return;
                if (m.Any(x => x.Id == e.Id && x.Feed == e.Feed && !x.Had))
                {
                    Taker = S.T("win.ruleTakes", ("rule", rule.Name));
                    return;
                }
            }
            catch (EngineError) { }
        }
    }

    // --- What can be done -------------------------------------------------------------------

    public Task AddFeed(string url) => Do(() => model.Backend.Send("add_feed", Wire.Args(("url", url.Trim()))));
    public Task RemoveFeed(string url) => Do(() => model.Backend.Send("remove_feed", Wire.Args(("url", url))));
    public Task RenameFeed(string url, string? name) => Do(() => model.Backend.Send("rename_feed", Wire.Args(("url", url), ("name", name))));
    public Task Refresh() => Do(() => model.Backend.Send("refresh_feeds", Wire.Args(("url", Chosen.Length == 0 ? null : Chosen))));
    public Task ReadAll() => Do(() => model.Backend.Send("mark_read", Wire.Args(("url", Chosen.Length == 0 ? null : Chosen))));
    public Task MarkRead(EntryRow e) => Do(() => model.Backend.Send("mark_read", Wire.Args(("url", e.Feed), ("ids", Wire.List([e.Id])))));

    /// <summary>The entry's torrent in the add dialog; once added, the feed knows it was.</summary>
    public AddFlow? Download(EntryRow e)
    {
        if (e.Item.Torrent is not { } torrent) return null;
        var flow = new AddFlow(model, Source.Link(torrent));
        flow.Done += () => _ = Do(() => model.Backend.Send("feed_item_added", Wire.Args(("url", e.Feed), ("id", e.Id))));
        _ = MarkRead(e);
        return flow;
    }

    private async Task Do(Func<Task> work)
    {
        try { await work(); }
        catch (EngineError e) { model.Say(e); }
        await Load();
    }

    // --- The rules ----------------------------------------------------------------------------

    private FeedRule draft = new();
    /// <summary>The rule being edited.</summary>
    public FeedRule Draft { get => draft; private set { draft = value; Changed(); } }
    /// <summary>The name it had when saved; null for a new one.</summary>
    public string? Was { get; private set; }

    private string matchCount = "", matchNote = "";
    public string MatchCount { get => matchCount; private set => Set(ref matchCount, value); }
    public string MatchNote { get => matchNote; private set => Set(ref matchNote, value); }

    public void Edit(string? name)
    {
        Was = name;
        Draft = View.Rules.FirstOrDefault(r => r.Name == name) ?? new FeedRule { OncePerEpisode = true };
        _ = Match();
    }

    public void Change(Func<FeedRule, FeedRule> edit)
    {
        Draft = edit(Draft);
        _ = Match();
    }

    private int matching;

    /// <summary>What the draft matches in the feeds now.</summary>
    public async Task Match()
    {
        var mine = ++matching;
        List<RuleMatch> found;
        try { found = await model.Backend.Call<List<RuleMatch>>("match_rule", Wire.Args(("rule", Wire.Node(Draft)))); }
        catch (EngineError) { found = []; }
        if (mine != matching) return;
        Matches.Clear();
        foreach (var m in found) Matches.Add(m);
        MatchCount = S.Plural("rules.matchCount", found.Count);
        MatchNote = View.Feeds.Count == 0 ? S.T("rules.noFeeds") : found.Count == 0 ? S.T("rules.noMatches") : S.T("rules.matchesNote");
    }

    /// <summary>Saves the draft; false (and why, said) when the engine would not.</summary>
    public async Task<bool> Save()
    {
        try
        {
            var rule = Draft with { Name = Draft.Name.Trim() };
            await writing.WaitAsync();
            try { await model.Backend.Send("save_rule", Wire.Args(("rule", Wire.Node(rule)), ("was", Was))); }
            finally { writing.Release(); }
            Was = rule.Name;
            await Load();
            return true;
        }
        catch (EngineError e)
        {
            model.Say(e);
            return false;
        }
    }

    public async Task RemoveRule(string name)
    {
        await Do(() => model.Backend.Send("remove_rule", Wire.Args(("name", name))));
        Edit(View.Rules.FirstOrDefault()?.Name);
    }

    public Task SetOn(string name, bool on)
    {
        if (View.Rules.FirstOrDefault(r => r.Name == name) is not { } r) return Task.CompletedTask;
        // The rule open in the editor keeps its switch at once: a Save of other edits never
        // turns back on what was just turned off.
        if (Was == name) draft = draft with { On = on };
        return Do(async () =>
        {
            await writing.WaitAsync();
            try { await model.Backend.Send("save_rule", Wire.Args(("rule", Wire.Node(r with { On = on })), ("was", name))); }
            finally { writing.Release(); }
        });
    }

    /// <summary>A rule's writes go one at a time, in the order they were asked for.</summary>
    private readonly SemaphoreSlim writing = new(1, 1);

    public Task SetOptions(uint everyMinutes, bool auto) =>
        Do(() => model.Backend.Send("set_feed_options", Wire.Args(("every_minutes", everyMinutes), ("auto", auto))));
}
