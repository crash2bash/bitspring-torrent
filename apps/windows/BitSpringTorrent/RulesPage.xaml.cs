using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;

namespace BitSpringTorrent;

/// <summary>The download rules: a page of the window over the feeds.</summary>
public sealed partial class RulesPage : UserControl
{
    public Feeds Feeds { get; }
    private readonly AppModel model;
    private readonly MainWindow window;
    private readonly Action back;
    private Strings S => model.S;
    private bool filling;

    public static string TakeWord { get; private set; } = "";
    public static string HadWord { get; private set; } = "";

    public RulesPage(Feeds feeds, AppModel model, MainWindow window, Action back)
    {
        Feeds = feeds;
        this.model = model;
        this.window = window;
        this.back = back;
        TakeWord = model.S.T("win.take");
        HadWord = model.S.T("win.passedBy");
        InitializeComponent();
        TitleWord.Text = S.T("rules.title");
        NewWord.Text = S.T("rules.new");
        EveryWord.Text = S.T("rules.every");
        MinutesWord.Text = S.T("rules.minutes");
        AutoBox.Content = S.T("rules.auto");
        RemoveButton.Content = S.T("rules.remove");
        DiscardButton.Content = S.T("rules.discard");
        SaveButton.Content = S.T("rules.save");
        NameBox.Header = S.T("rules.name");
        NameBox.PlaceholderText = S.T("rules.namePlaceholder");
        MustBox.Header = S.T("rules.must");
        MustBox.PlaceholderText = S.T("rules.mustPlaceholder");
        MustNotBox.Header = S.T("rules.mustNot");
        MustNotBox.PlaceholderText = S.T("rules.mustNotPlaceholder");
        RegexBox.Content = S.T("rules.regex");
        EpisodesBox.Content = S.T("rules.episodes");
        ToolTipService.SetToolTip(EpisodesBox, S.T("rules.episodesHint"));
        PausedBox.Content = S.T("rules.paused");
        FeedWord.Text = S.T("rules.feeds");
        CategoryBox.Header = S.T("category.of");
        FolderBox.Header = S.T("rules.folder");
        FolderBox.PlaceholderText = S.T("rules.folderAuto");
        ToolTipService.SetToolTip(FolderButton, S.T("rules.folderTitle"));
        MatchesWord.Text = S.T("rules.matches");
        ToolTipService.SetToolTip(BackButton, S.T("common.back"));

        filling = true;
        EveryBox.Value = Feeds.View.EveryMinutes;
        AutoBox.IsChecked = Feeds.View.Auto;
        filling = false;
        Feeds.Edit(Feeds.View.Rules.FirstOrDefault()?.Name);
        Fill();
        if (Feeds.Rules.Count > 0) RuleList.SelectedIndex = 0;
    }

    /// <summary>The editor as the draft is.</summary>
    private void Fill()
    {
        filling = true;
        var r = Feeds.Draft;
        RuleTitle.Text = Feeds.Was ?? S.T("rules.new");
        RemoveButton.Visibility = Feeds.Was != null ? Visibility.Visible : Visibility.Collapsed;
        NameBox.Text = r.Name;
        MustBox.Text = r.Must;
        MustNotBox.Text = r.MustNot;
        WordsHint.Text = S.T(r.Regex ? "rules.regexHint" : "rules.wordsHint");
        RegexBox.IsChecked = r.Regex;
        EpisodesBox.IsChecked = r.OncePerEpisode;
        PausedBox.IsChecked = r.Paused;
        ShowFeeds();
        CategoryBox.Items.Clear();
        CategoryBox.Items.Add(new ComboBoxItem { Content = S.T("category.none"), Tag = "" });
        foreach (var c in model.Categories) CategoryBox.Items.Add(new ComboBoxItem { Content = c, Tag = c });
        CategoryBox.SelectedIndex = r.Category is { } cat ? Math.Max(0, model.Categories.IndexOf(cat) + 1) : 0;
        FolderBox.Text = r.Folder ?? "";
        FolderClear.Visibility = r.Folder != null ? Visibility.Visible : Visibility.Collapsed;
        SaveButton.IsEnabled = r.Name.Trim().Length > 0;
        filling = false;
    }

    private void Change(Func<FeedRule, FeedRule> edit)
    {
        if (filling) return;
        Feeds.Change(edit);
        SaveButton.IsEnabled = Feeds.Draft.Name.Trim().Length > 0;
    }

    private void OnBack(object sender, RoutedEventArgs e) => back();

    private void OnRule(object sender, SelectionChangedEventArgs e)
    {
        if (RuleList.SelectedItem is RuleLine line && line.Name != Feeds.Was)
        {
            Feeds.Edit(line.Name);
            Fill();
        }
    }

    private void OnNew(object sender, RoutedEventArgs e)
    {
        RuleList.SelectedItem = null;
        Feeds.Edit(null);
        Fill();
        NameBox.Focus(FocusState.Programmatic);
    }

    private void OnSwitch(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleSwitch { Tag: string name } sw && Feeds.View.Rules.FirstOrDefault(r => r.Name == name) is { } r && r.On != sw.IsOn)
            _ = Feeds.SetOn(name, sw.IsOn);
    }

    private void OnText(object sender, TextChangedEventArgs e)
    {
        var name = NameBox.Text;
        var must = MustBox.Text;
        var mustNot = MustNotBox.Text;
        Change(r => r with { Name = name, Must = must, MustNot = mustNot });
    }

    private void OnChecks(object sender, RoutedEventArgs e)
    {
        var regex = RegexBox.IsChecked == true;
        var episodes = EpisodesBox.IsChecked == true;
        var paused = PausedBox.IsChecked == true;
        WordsHint.Text = S.T(regex ? "rules.regexHint" : "rules.wordsHint");
        Change(r => r with { Regex = regex, OncePerEpisode = episodes, Paused = paused });
    }

    /// <summary>The feeds' button and its menu as the draft has them: none chosen is all of
    /// them; a rule carried over that looks at several keeps them all.</summary>
    private void ShowFeeds()
    {
        var chosen = Feeds.Draft.Feeds;
        var menu = new MenuFlyout { Placement = Microsoft.UI.Xaml.Controls.Primitives.FlyoutPlacementMode.BottomEdgeAlignedLeft };
        var all = new ToggleMenuFlyoutItem { Text = S.T("rules.allFeeds"), IsChecked = chosen.Count == 0 };
        all.Click += (_, _) =>
        {
            Change(r => r with { Feeds = [] });
            ShowFeeds();
        };
        menu.Items.Add(all);
        if (Feeds.View.Feeds.Count > 0) menu.Items.Add(new MenuFlyoutSeparator());
        foreach (var f in Feeds.View.Feeds)
        {
            var url = f.Url;
            var item = new ToggleMenuFlyoutItem { Text = f.Name, IsChecked = chosen.Contains(url) };
            item.Click += (_, _) =>
            {
                var on = item.IsChecked;
                Change(r => r with { Feeds = on ? [.. r.Feeds.Where(u => u != url), url] : [.. r.Feeds.Where(u => u != url)] });
                ShowFeeds();
            };
            menu.Items.Add(item);
        }
        FeedBox.Flyout = menu;
        FeedBox.Content = chosen.Count == 0
            ? S.T("rules.allFeeds")
            : string.Join(", ", chosen.Select(u => Feeds.View.Feeds.FirstOrDefault(f => f.Url == u)?.Name ?? u));
    }

    private void OnCategoryPicked(object sender, SelectionChangedEventArgs e)
    {
        if (CategoryBox.SelectedItem is ComboBoxItem { Tag: string c }) Change(r => r with { Category = c.Length == 0 ? null : c });
    }

    private async void OnFolder(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.Downloads };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(window));
        if (await picker.PickSingleFolderAsync() is not { } folder) return;
        Change(r => r with { Folder = folder.Path });
        Fill();
    }

    private void OnFolderClear(object sender, RoutedEventArgs e)
    {
        Change(r => r with { Folder = null });
        Fill();
    }

    private async void OnSave(object sender, RoutedEventArgs e)
    {
        if (!await Feeds.Save()) return;
        Fill();
        RuleList.SelectedItem = Feeds.Rules.FirstOrDefault(r => r.Name == Feeds.Was);
    }

    private void OnDiscard(object sender, RoutedEventArgs e)
    {
        Feeds.Edit(Feeds.Was);
        Fill();
    }

    private async void OnRemove(object sender, RoutedEventArgs e)
    {
        if (Feeds.Was is not { } name) return;
        await Feeds.RemoveRule(name);
        Fill();
        if (Feeds.Rules.Count > 0) RuleList.SelectedIndex = 0;
    }

    private void OnEvery(NumberBox sender, NumberBoxValueChangedEventArgs args)
    {
        if (!filling && !double.IsNaN(args.NewValue)) _ = Feeds.SetOptions((uint)args.NewValue, AutoBox.IsChecked == true);
    }

    private void OnAuto(object sender, RoutedEventArgs e)
    {
        if (!filling) _ = Feeds.SetOptions((uint)(double.IsNaN(EveryBox.Value) ? 15 : EveryBox.Value), AutoBox.IsChecked == true);
    }

    /// <summary>A match taken by hand: what was in the feeds before the rule was made.</summary>
    private void OnTake(object sender, RoutedEventArgs e)
    {
        if (sender is not Button { Tag: RuleMatch m }) return;
        var row = Feeds.Entries.FirstOrDefault(x => x.Feed == m.Feed && x.Id == m.Id)
            ?? (Feeds.View.Feeds.FirstOrDefault(f => f.Url == m.Feed)?.Items.FirstOrDefault(i => i.Id == m.Id) is { } item ? Entry(m.Feed, item) : null);
        if (row != null && Feeds.Download(row) is { } flow) _ = window.ShowAdd(flow);
    }

    private EntryRow Entry(string feed, FeedItem item)
    {
        var row = new EntryRow(feed, item.Id);
        row.Update(item, "", S);
        return row;
    }
}
