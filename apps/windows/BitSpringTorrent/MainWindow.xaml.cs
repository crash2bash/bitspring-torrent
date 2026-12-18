using System.ComponentModel;
using System.Runtime.InteropServices;
using BitSpringTorrent.Core;
using Microsoft.UI;
using Microsoft.UI.Input;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;
using Windows.Storage;
using Windows.UI;

namespace BitSpringTorrent;

public sealed partial class MainWindow : Window
{
    public AppModel Model { get; }
    private readonly Launch launch;
    private Strings S => Model.S;
    private bool picking;

    public MainWindow(AppModel model, Launch launch)
    {
        Model = model;
        this.launch = launch;
        InitializeComponent();
        Title = "BitSpring Torrent";

        // The content reaches the window's top; Windows draws its buttons over it, tall.
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(TitleBar);
        var bar = AppWindow.TitleBar;
        bar.PreferredHeightOption = TitleBarHeightOption.Tall;
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        bar.ButtonForegroundColor = Look.Porcelain;
        bar.ButtonInactiveForegroundColor = Look.MistDim;
        bar.ButtonHoverBackgroundColor = Color.FromArgb(0x1A, 255, 255, 255);
        bar.ButtonPressedBackgroundColor = Color.FromArgb(0x26, 255, 255, 255);
        var icon = Path.Combine(AppContext.BaseDirectory, "Assets", "icon.ico");
        if (File.Exists(icon)) AppWindow.SetIcon(icon);
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.PreferredMinimumWidth = 960;
            p.PreferredMinimumHeight = 560;
        }

        var scale = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;
        var (w, h) = launch.Size ?? (1280, 800);
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        var size = new SizeInt32((int)Math.Min(w * scale, area.Width), (int)Math.Min(h * scale, area.Height));
        AppWindow.MoveAndResize(new RectInt32(area.X + (area.Width - size.Width) / 2, area.Y + (area.Height - size.Height) / 2, size.Width, size.Height));

        Words();
        Root.Loaded += (_, _) =>
        {
            Passthrough();
            loaded.TrySetResult();
            TabBarUnder(TransfersTab);
            // The list has the keys at the start, not the search box.
            List.Focus(FocusState.Programmatic);
            void First(object? s, object e)
            {
                CompositionTarget.Rendering -= First;
                App.Note($"Ready: {App.SinceStart()} ms from the process's start to the first frame");
            }
            CompositionTarget.Rendering += First;
        };
        TitleBar.SizeChanged += (_, _) => Passthrough();
        Model.Session.PropertyChanged += OnSession;
        Model.Inspector.PropertyChanged += OnInspector;
        Model.Categories.CollectionChanged += (_, _) => FillCategories();
        Model.PropertyChanged += OnModel;
        FillCategories();
        SetButton.Flyout = LimitsFlyout(FlyoutPlacementMode.TopEdgeAlignedRight);
        if (launch.Filter is { } f && Enum.TryParse<Filter>(f, true, out var filter)) Model.Filter = filter;
        if (launch.Show is "files" or "peers" or "trackers" or "info") ShowTab(launch.Show);
        // The photographs of what is edited at a page's foot (the web seeds, the tags) show its foot.
        if (launch.Show is "trackers" or "info") Root.Loaded += async (_, _) =>
        {
            await Task.Delay(1200);
            InspectorScroll.ChangeView(null, InspectorScroll.ScrollableHeight, null, true);
        };
        if (launch.Show == "magnet") Root.Loaded += async (_, _) => await ShowAdd(new AddFlow(Model));
        if (launch.Show?.StartsWith("settings") == true) Root.Loaded += async (_, _) =>
        {
            await Task.Delay(1200);
            ShowSettings(launch.Show.Split(':') is [_, var part] ? part : null);
        };
        if (launch.Show == "create") Root.Loaded += async (_, _) => { await Task.Delay(800); await ShowCreate(@"D:\Media\Films\Sintel"); };
        if (launch.Show == "feeds") Root.Loaded += async (_, _) => { await Task.Delay(800); ShowFeeds(); };
        if (launch.Show == "rules") Root.Loaded += async (_, _) => { await Task.Delay(800); ShowRules(); };
        if (launch.Show == "options") Root.Loaded += async (_, _) =>
        {
            await Task.Delay(1500);
            if (Model.Focus is { } id) await ShowOptions(id);
        };
        if (launch.Show == "limits") Root.Loaded += async (_, _) =>
        {
            // Once the settings have come, so the flyout shows them.
            await Task.Delay(1500);
            SetButton.Flyout.ShowAt(SetButton);
        };
    }

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    /// <summary>The words of the window that do not change with the torrents.</summary>
    private void Words()
    {
        SearchBox.PlaceholderText = S.T("mac.search");
        TransfersTab.Content = S.T("mac.transfers");
        FeedsWord.Text = S.T("feeds.title");
        AddWord.Text = S.T("action.add");
        MagnetWord.Text = S.T("win.magnet");
        AddFeedWord.Text = S.T("feeds.add");
        RulesWord.Text = S.T("rules.title");
        RefreshWord.Text = S.T("feeds.refresh");
        ReadAllWord.Text = S.T("feeds.readAll");
        PauseWord.Text = S.T("action.pause");
        RemoveWord.Text = S.T("action.remove");
        LimitsWord.Text = S.T("mac.limitsTitle");
        ToolTipService.SetToolTip(SettingsButton, S.T("action.settings"));
        ToolTipService.SetToolTip(MoreButton, S.T("win.more"));
        HeadName.Text = S.T("mac.col.name");
        HeadSize.Text = S.T("mac.col.size");
        HeadPieces.Text = S.T("details.pieces");
        HeadDone.Text = S.T("mac.col.done");
        HeadDown.Text = S.T("mac.col.down");
        HeadUp.Text = S.T("mac.col.up");
        HeadLeft.Text = S.T("mac.col.left");
        EmptyTitle.Text = S.T("list.empty.title");
        EmptyText.Text = S.T("list.empty.text");
        NoMatchText.Text = S.T("list.noMatch");
        NoneSelected.Text = S.T("mac.noneSelected");
        InWord.Text = S.T("mac.in");
        PrivateWord.Text = S.T("mac.private");
        LeftWord.Text = " " + S.T("mac.left");
        ToOthersWord.Text = " " + S.T("mac.toOthers");
        ReceivedWord.Text = S.T("mac.received");
        SentWord.Text = S.T("mac.sent");
        RatioWord.Text = S.T("mac.ratio");
        WatchWord.Text = S.T("mac.watchIn");
        ToolTipService.SetToolTip(RevealButton, S.T("action.reveal"));
        ToolTipService.SetToolTip(InspectorMore, S.T("win.more"));
        FilesTab.Content = S.T("details.files");
        PeersTab.Content = S.T("details.peers");
        TrackersTab.Content = S.T("details.trackers");
        InfoTab.Content = S.T("mac.info");
        InfoHashWord.Text = S.T("details.hash");
        InfoTagsWord.Text = S.T("tags.title");
        TagBox.PlaceholderText = S.T("tags.add");
        AddTrackersButton.Content = S.T("trackers.add");
        AnnounceButton.Content = S.T("trackers.askAll");
        AddSeedsButton.Content = S.T("webseeds.add");
        SeedsWord.Text = S.T("webseeds.address");
        InfoFolderWord.Text = S.T("details.folder");

        MoreMenu.Items.Add(Item(S.T("action.resume"), "", () => Model.Resume(Model.Chosen)));
        MoreMenu.Items.Add(Item(S.T("action.startNow"), "", () => Model.StartNow(Model.Chosen)));
        MoreMenu.Items.Add(Item(S.T("mac.recheck"), "", () => Model.Recheck(Model.Chosen)));
        MoreMenu.Items.Add(Item(S.T("create.open"), "\uE8F4", () => _ = ShowCreate()));
        MoreMenu.Items.Add(new MenuFlyoutSeparator());
        MoreMenu.Items.Add(Item(S.T("menu.selectAll"), "", () => List.SelectAll()));
    }

    private static MenuFlyoutItem Item(string text, string glyph, Action act)
    {
        var item = new MenuFlyoutItem { Text = text, Icon = new FontIcon { Glyph = glyph } };
        item.Click += (_, _) => act();
        return item;
    }

    /// <summary>The search box takes the pointer; the rest of the title bar drags the window.</summary>
    private void Passthrough()
    {
        if (SearchBox.XamlRoot is not { } root) return;
        var scale = root.RasterizationScale;
        var at = SearchBox.TransformToVisual(null).TransformPoint(new Windows.Foundation.Point(0, 0));
        var rect = new RectInt32((int)(at.X * scale), (int)(at.Y * scale), (int)(SearchBox.ActualWidth * scale), (int)(SearchBox.ActualHeight * scale));
        InputNonClientPointerSource.GetForWindowId(AppWindow.Id).SetRegionRects(NonClientRegionKind.Passthrough, [rect]);
    }

    // --- Following the model ----------------------------------------------------------------

    private void OnModel(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName == nameof(AppModel.Focus)) ShowPicked();
    }

    private void OnSession(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(SessionPanel.DownGraph) or nameof(SessionPanel.UpGraph))
        {
            Spark.Show(Model.Session.DownGraph, Model.Session.UpGraph);
            ShowSpeedInTitle();
        }
        if (e.PropertyName == nameof(SessionPanel.Limits)) FeedsBadgeCount();
    }

    private void FeedsBadgeCount()
    {
        var unread = Model.Snapshot?.FeedsUnread ?? 0;
        FeedsBadge.Value = unread;
        FeedsBadge.Visibility = unread > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnInspector(object? sender, PropertyChangedEventArgs e)
    {
        FeedsBadgeCount();
        var i = Model.Inspector;
        // The inspector's pause follows its torrent's state, which changes without a property
        // of its own saying so (Tone, StateWords do).
        var running = i.State.IsRunning() || i.State == TorrentState.Queued;
        var glyph = running ? "" : "";
        if (InspectorPauseGlyph.Glyph != glyph)
        {
            InspectorPauseGlyph.Glyph = glyph;
            ToolTipService.SetToolTip(InspectorPause, S.T(running ? "action.pause" : "action.resume"));
        }
        switch (e.PropertyName)
        {
            case nameof(InspectorPanel.Id):
                InfoFolder.Text = Model.Focused?.OutputFolder ?? "";
                break;
            case nameof(InspectorPanel.TrackersCount):
            case nameof(InspectorPanel.FilesCount):
            case nameof(InspectorPanel.PeersCount):
                FilesTab.Content = Counted(S.T("details.files"), i.FilesCount);
                PeersTab.Content = Counted(S.T("details.peers"), i.PeersCount);
                TrackersTab.Content = Counted(S.T("details.trackers"), i.TrackersCount);
                break;
        }
        // The web seeds' heading, only over some.
        SeedsWord.Visibility = i.WebSeedRows.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        // The toolbar's pause follows what is picked.
        var allPaused = Model.Torrents.Where(t => Model.Chosen.Contains(t.Id)).All(t => !t.State.IsRunning() && t.State != TorrentState.Queued);
        PauseGlyph.Glyph = allPaused ? "" : "";
        PauseWord.Text = S.T(allPaused ? "action.resume" : "action.pause");
    }

    private static string Counted(string word, string count) => count.Length > 0 ? $"{word}  {count}" : word;

    private void FillCategories()
    {
        var chosen = Model.Category;
        CategoryBox.Items.Clear();
        CategoryBox.Items.Add(new ComboBoxItem { Content = S.T("mac.anyCategory"), Tag = "" });
        foreach (var c in Model.Categories) CategoryBox.Items.Add(new ComboBoxItem { Content = c, Tag = c });
        CategoryBox.SelectedIndex = chosen == null ? 0 : Math.Max(0, Model.Categories.IndexOf(chosen) + 1);
    }

    /// <summary>The list's selection follows the model's when the model picks (at the start,
    /// when the picked torrent goes).</summary>
    private void ShowPicked()
    {
        if (picking) return;
        if (launch.Select is { } name && Model.Rows.FirstOrDefault(r => r.Name.StartsWith(name, StringComparison.OrdinalIgnoreCase)) is { } wanted && Model.Focus != wanted.Id)
        {
            Model.Picked([wanted.Id], wanted.Id);
            return;
        }
        var row = Model.Rows.FirstOrDefault(r => r.Id == Model.Focus);
        if (row == null)
        {
            // The torrent shown is not in the list (a search hides it) and nothing is picked:
            // no row stays lit for commands that would not act on it.
            if (Model.Selection.Count == 0 && List.SelectedItems.Count > 0)
            {
                picking = true;
                List.SelectedItems.Clear();
                picking = false;
            }
            return;
        }
        if (List.SelectedItems.Contains(row)) return;
        picking = true;
        List.SelectedItem = row;
        List.ScrollIntoView(row);
        picking = false;
    }

    // --- The list ---------------------------------------------------------------------------

    private void OnSearch(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (OnFeedsTab && feeds != null) feeds.Search = sender.Text;
        else Model.Search = sender.Text;
    }

    private void OnFilter(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: FilterItem f } b)
        {
            Model.Filter = f.Filter;
            b.IsChecked = true;
        }
    }

    private void OnCategory(object sender, SelectionChangedEventArgs e)
    {
        if (CategoryBox.SelectedItem is ComboBoxItem { Tag: string c }) Model.Category = c.Length == 0 ? null : c;
    }

    private void OnPicked(object sender, SelectionChangedEventArgs e)
    {
        if (picking) return;
        picking = true;
        var rows = List.SelectedItems.OfType<TorrentRow>().ToList();
        var last = e.AddedItems.OfType<TorrentRow>().LastOrDefault() ?? rows.LastOrDefault();
        Model.Picked(rows.Select(r => r.Id), last?.Id);
        picking = false;
        OnInspector(this, new PropertyChangedEventArgs(nameof(InspectorPanel.Id)));
    }

    private void OnListSize(object sender, SizeChangedEventArgs e) => Columns.Shared.Fit(e.NewSize.Width);

    /// <summary>A narrower window gives the inspector a little less, the list the rest.</summary>
    private void OnBodySize(object sender, SizeChangedEventArgs e) =>
        InspectorColumn.Width = new GridLength(e.NewSize.Width < 1180 ? 336 : 372);

    /// <summary>"Watch in BitSpring Video", or just "Watch" where that does not fit.</summary>
    private void OnWatchSize(object sender, SizeChangedEventArgs e)
    {
        var full = S.T("mac.watchIn");
        var probe = new TextBlock { Text = full, FontFamily = WatchWord.FontFamily, FontSize = WatchWord.FontSize };
        probe.Measure(new Windows.Foundation.Size(double.PositiveInfinity, double.PositiveInfinity));
        WatchWord.Text = probe.DesiredSize.Width + 12 + 21 + 24 <= e.NewSize.Width ? full : S.T("action.watch");
    }

    private void OnListKey(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Delete)
        {
            OnRemove(sender, e);
            e.Handled = true;
        }
    }

    /// <summary>What can be done to the torrents picked: on a right click, the row under the
    /// pointer is picked first if it was not.</summary>
    private void OnRowMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is TorrentRow row && !List.SelectedItems.Contains(row))
            List.SelectedItem = row;
        var ids = Model.Chosen;
        if (ids.Count == 0) return;
        var torrents = Model.Torrents.Where(t => ids.Contains(t.Id)).ToList();
        var menu = new MenuFlyout();
        if (torrents.Any(t => t.State.IsRunning() || t.State == TorrentState.Queued))
            menu.Items.Add(Item(S.T("action.pause"), "", () => Model.Pause(ids)));
        if (torrents.Any(t => !t.State.IsRunning()))
            menu.Items.Add(Item(S.T("action.resume"), "", () => Model.Resume(ids)));
        menu.Items.Add(Item(S.T("action.startNow"), "", () => Model.StartNow(ids)));
        menu.Items.Add(new MenuFlyoutSeparator());

        var priority = new MenuFlyoutSubItem { Text = S.T("priority.title"), Icon = new FontIcon { Glyph = "" } };
        foreach (var p in new[] { Priority.High, Priority.Normal, Priority.Low })
        {
            var item = new RadioMenuFlyoutItem { Text = S.T("priority." + p.ToString().ToLowerInvariant()), GroupName = "priority", IsChecked = torrents.All(t => t.Priority == p) };
            item.Click += (_, _) => Model.SetPriority(ids, p);
            priority.Items.Add(item);
        }
        menu.Items.Add(priority);
        var order = new ToggleMenuFlyoutItem { Text = S.T("order.inOrder"), IsChecked = torrents.All(t => t.InOrder) };
        order.Click += (_, _) => Model.SetInOrder(ids, order.IsChecked);
        menu.Items.Add(order);
        // Only one that has everything has it to show a piece at a time.
        if (torrents.All(t => t.HasEverything))
        {
            var super = new ToggleMenuFlyoutItem { Text = S.T("menu.superSeed"), IsChecked = torrents.All(t => t.SuperSeed) };
            ToolTipService.SetToolTip(super, S.T("menu.superSeedHint"));
            super.Click += (_, _) => Model.SetSuperSeed(ids, super.IsChecked);
            menu.Items.Add(super);
        }
        if (Model.Categories.Count > 0)
        {
            var category = new MenuFlyoutSubItem { Text = S.T("win.category"), Icon = new FontIcon { Glyph = "" } };
            foreach (var c in Model.Categories.Prepend(""))
            {
                var name = c.Length == 0 ? null : c;
                var item = new RadioMenuFlyoutItem { Text = name ?? S.T("category.none"), GroupName = "category", IsChecked = torrents.All(t => t.Category == name) };
                item.Click += (_, _) => Model.SetCategory(ids, name);
                category.Items.Add(item);
            }
            menu.Items.Add(category);
        }
        menu.Items.Add(Item(S.T("mac.recheck"), "", () => Model.Recheck(ids)));
        menu.Items.Add(Item(S.T("menu.copyMagnet"), "\uE8C8", () => Model.CopyMagnets(ids)));
        if (torrents.Any(t => t.State == TorrentState.Moving))
            menu.Items.Add(Item(S.T("win.cancelMove"), "\uE711", () => { foreach (var t in torrents.Where(t => t.State == TorrentState.Moving)) Model.CancelMove(t.Id); }));
        menu.Items.Add(new MenuFlyoutSeparator());
        if (ids.Count == 1)
        {
            var id = ids[0];
            menu.Items.Add(Item(S.T("win.options"), "\uE713", () => _ = ShowOptions(id)));
            menu.Items.Add(Item(S.T("move.do"), "\uE8DE", () => _ = PickAndMove(id)));
            menu.Items.Add(Item(S.T("action.reveal"), "", () => Model.Reveal(id)));
            menu.Items.Add(Item(S.T("menu.copyHash"), "", () => Copy(id)));
            menu.Items.Add(Item(S.T("menu.copyName"), "", () => Copy(torrents[0].Name)));
            menu.Items.Add(new MenuFlyoutSeparator());
        }
        menu.Items.Add(Item(S.T("menu.remove"), "", () => _ = ConfirmRemove(ids)));
        menu.ShowAt(sender as UIElement, e.GetPosition(sender as UIElement));
    }

    private static void Copy(string text)
    {
        var data = new DataPackage();
        data.SetText(text);
        Clipboard.SetContent(data);
    }

    // --- Commands ---------------------------------------------------------------------------

    private void OnPauseResume(object sender, RoutedEventArgs e)
    {
        var ids = Model.Chosen;
        var running = Model.Torrents.Where(t => ids.Contains(t.Id)).Any(t => t.State.IsRunning() || t.State == TorrentState.Queued);
        if (running) Model.Pause(ids);
        else Model.Resume(ids);
    }

    private void OnInspectorPause(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is not { } id) return;
        if (Model.Inspector.State.IsRunning() || Model.Inspector.State == TorrentState.Queued) Model.Pause([id]);
        else Model.Resume([id]);
    }

    private void OnRemove(object sender, RoutedEventArgs e) => _ = ConfirmRemove(Model.Chosen);

    private async Task ConfirmRemove(List<string> ids)
    {
        if (ids.Count == 0) return;
        var name = ids.Count == 1 ? Model.Torrents.FirstOrDefault(t => t.Id == ids[0])?.Name : null;
        var dialog = new ContentDialog
        {
            XamlRoot = Root.XamlRoot,
            Title = name != null ? S.T("remove.titleNamed", ("name", name)) : S.Plural("remove.title", ids.Count),
            Content = new TextBlock { Text = S.T("remove.text"), TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = S.T("remove.keepFiles"),
            SecondaryButtonText = S.T("remove.deleteFiles"),
            CloseButtonText = S.T("common.cancel"),
            DefaultButton = ContentDialogButton.Primary,
            RequestedTheme = ElementTheme.Dark,
        };
        switch (await Present(dialog))
        {
            case ContentDialogResult.Primary: Model.Remove(ids, false); break;
            case ContentDialogResult.Secondary: Model.Remove(ids, true); break;
        }
    }

    private void OnWatch(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is { } id && Model.Inspector.PlayFile is { } file) Model.Play(id, file);
    }

    private void OnReveal(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is { } id) Model.Reveal(id);
    }

    private void OnInspectorMore(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is not { } id) return;
        var menu = new MenuFlyout();
        menu.Items.Add(Item(S.T("win.options"), "\uE713", () => _ = ShowOptions(id)));
        menu.Items.Add(Item(S.T("files.openFolder"), "\uE8E5", () => Model.OpenPlace(id, "")));
        if (Model.Inspector.PlayFile is { } play) menu.Items.Add(Item(S.T("action.stream"), "\uE8C8", () => Model.CopyStream(id, play)));
        menu.Items.Add(Item(S.T("menu.copyMagnet"), "\uE8C8", () => Model.CopyMagnets([id])));
        if (Model.Inspector.Moving) menu.Items.Add(Item(S.T("win.cancelMove"), "\uE711", () => Model.CancelMove(id)));
        else menu.Items.Add(Item(S.T("move.do"), "\uE8DE", () => _ = PickAndMove(id)));
        menu.Items.Add(Item(S.T("action.startNow"), "\uE7C8", () => Model.StartNow([id])));
        menu.Items.Add(Item(S.T("mac.recheck"), "\uE721", () => Model.Recheck([id])));
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(Item(S.T("menu.copyHash"), "\uE8C8", () => Copy(id)));
        menu.Items.Add(Item(S.T("menu.remove"), "\uE74D", () => _ = ConfirmRemove([id])));
        menu.ShowAt(InspectorMore);
    }

    // --- Trackers, web seeds, tags ------------------------------------------------------------------

    private async void OnAddTrackers(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is not { } id) return;
        if (await AskText(S.T("trackers.add"), "", S.T("trackers.addLabel"), lines: true) is { Length: > 0 } typed) Model.AddTrackers(id, typed);
    }

    private void OnAnnounce(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is { } id) Model.Announce([id]);
    }

    private async void OnAddSeeds(object sender, RoutedEventArgs e)
    {
        if (Model.Focus is not { } id) return;
        if (await AskText(S.T("webseeds.add"), "", S.T("webseeds.addLabel"), lines: true) is { Length: > 0 } typed)
            Model.AddWebSeeds(id, typed.Split('\n', '\r'));
    }

    /// <summary>A tracker's menu: asked now, moved to another tier, removed.</summary>
    private void OnTrackerMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: TrackerRow tracker } at || Model.Focus is not { } id) return;
        var menu = new MenuFlyout();
        menu.Items.Add(Item(S.T("trackers.ask"), "\uE72C", () => Model.Announce([id], tracker.Url)));
        var tiers = new MenuFlyoutSubItem { Text = S.T("trackers.tier") };
        var last = Model.Inspector.TrackerRows.Select(r => r.Tier).DefaultIfEmpty(0u).Max();
        for (var tier = 0u; tier <= last; tier++)
        {
            var t = tier;
            var item = new RadioMenuFlyoutItem { Text = (t + 1).ToString(), GroupName = "tier", IsChecked = tracker.Tier == t };
            item.Click += (_, _) => Model.SetTrackerTier(id, tracker.Url, t);
            tiers.Items.Add(item);
        }
        var fresh = new MenuFlyoutItem { Text = S.T("trackers.tierNew") };
        fresh.Click += (_, _) => Model.SetTrackerTier(id, tracker.Url, last + 1);
        tiers.Items.Add(fresh);
        menu.Items.Add(tiers);
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(Item(S.T("trackers.remove"), "\uE74D", () => Model.RemoveTracker(id, tracker.Url)));
        menu.ShowAt(at, e.GetPosition(at));
    }

    private void OnSeedMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: WebSeedRow seed } at || Model.Focus is not { } id) return;
        var menu = new MenuFlyout();
        menu.Items.Add(Item(S.T("webseeds.remove"), "\uE74D", () => Model.RemoveWebSeed(id, seed.Url)));
        menu.ShowAt(at, e.GetPosition(at));
    }

    private void OnTagOff(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: string tag } && Model.Focus is { } id) Model.SetTags([id], [], [tag]);
    }

    private void OnTagKey(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != Windows.System.VirtualKey.Enter || Model.Focus is not { } id) return;
        var tag = TagBox.Text.Trim();
        if (tag.Length == 0) return;
        // On the rows picked when the inspector's torrent is one of them, otherwise on it alone.
        Model.SetTags(Model.Chosen.Contains(id) ? Model.Chosen : [id], [tag], []);
        TagBox.Text = "";
        e.Handled = true;
    }

    /// <summary>The download speed where it shows without the window: in its title, which the
    /// taskbar shows (as the Tauri app's speed.rs did). Nothing at all when nothing comes.</summary>
    private void ShowSpeedInTitle()
    {
        var speed = Format.Speed(Model.Snapshot?.Session.DownloadSpeed ?? 0, S);
        var title = speed.Length > 0 ? $"{speed} · BitSpring Torrent" : "BitSpring Torrent";
        if (Title != title) Title = title;
    }

    // --- Making a torrent -------------------------------------------------------------------------

    public async Task ShowCreate(string? path = null)
    {
        await loaded.Task;
        await dialogs.WaitAsync();
        try
        {
            var dialog = new CreateDialog(new CreateFlow(Model), S, Hwnd) { XamlRoot = Root.XamlRoot };
            var showing = dialog.ShowAsync();
            if (path != null) await dialog.Measure(path);
            await showing;
        }
        finally { dialogs.Release(); }
    }

    // --- A torrent's options, a move ------------------------------------------------------------

    /// <summary>A torrent's own limits, priority, seeding and folder.</summary>
    public async Task ShowOptions(string id)
    {
        if (Model.Torrents.FirstOrDefault(t => t.Id == id) is not { } t) return;
        await loaded.Task;
        await dialogs.WaitAsync();
        try { await new OptionsDialog(Model, t, Hwnd) { XamlRoot = Root.XamlRoot }.ShowAsync(); }
        finally { dialogs.Release(); }
    }

    /// <summary>Move…: a folder from Windows' picker, then the move.</summary>
    private async Task PickAndMove(string id)
    {
        var picker = new Windows.Storage.Pickers.FolderPicker { SuggestedStartLocation = Windows.Storage.Pickers.PickerLocationId.Downloads };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, Hwnd);
        if (await picker.PickSingleFolderAsync() is { } folder) await MoveTo(Model, id, folder.Path, Root.XamlRoot);
    }

    /// <summary>Moves a torrent's files; files of its names found there are taken only when
    /// the person says so, in Windows' own dialog.</summary>
    public static Task MoveTo(AppModel model, string id, string folder, XamlRoot root) =>
        model.Move(id, folder, async (found, where) =>
        {
            // A dialog that was just closed is still going: one at a time.
            await Task.Delay(300);
            var name = model.Torrents.FirstOrDefault(t => t.Id == id)?.Name ?? id;
            var ask = new ContentDialog
            {
                XamlRoot = root,
                Title = model.S.T("move.foundTitle"),
                Content = new TextBlock { Text = model.S.Plural("move.foundAsk", found, ("name", name), ("folder", where)), TextWrapping = TextWrapping.Wrap },
                PrimaryButtonText = model.S.T("move.foundTake"),
                CloseButtonText = model.S.T("common.cancel"),
                DefaultButton = ContentDialogButton.Close,
                RequestedTheme = ElementTheme.Dark,
            };
            return await Present(ask) == ContentDialogResult.Primary;
        });

    // --- The speed limits ---------------------------------------------------------------------

    private LimitsPanel? limits;

    /// <summary>The limits' flyout, one for the window, from the session's bar or the command.</summary>
    private Flyout LimitsFlyout(FlyoutPlacementMode placement)
    {
        limits ??= new LimitsPanel(Model);
        var flyout = new Flyout { Content = limits, Placement = placement };
        flyout.Opening += (_, _) => limits.Fill();
        return flyout;
    }

    // --- The tabs: transfers, feeds ---------------------------------------------------------------

    private Feeds? feeds;
    private FeedsView? feedsView;
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? feedsTimer;
    private bool OnFeedsTab => FeedsHost.Visibility == Visibility.Visible;

    private void OnTransfers(object sender, RoutedEventArgs e) => ShowTransfers();
    private void OnFeeds(object sender, RoutedEventArgs e) => ShowFeeds();

    private void ShowTransfers()
    {
        TransfersTab.IsChecked = true;
        FeedsTab.IsChecked = false;
        TransfersTab.Content = S.T("mac.transfers");
        FeedsHost.Visibility = Visibility.Collapsed;
        TransfersBody.Visibility = Visibility.Visible;
        FeedCommands.Visibility = Visibility.Collapsed;
        TransferCommands.Visibility = Visibility.Visible;
        TabBarUnder(TransfersTab);
        feedsTimer?.Stop();
        SearchBox.PlaceholderText = S.T("mac.search");
        SearchBox.Text = Model.Search;
    }

    private void ShowFeeds()
    {
        feeds ??= new Feeds(Model);
        if (feedsView == null)
        {
            feedsView = new FeedsView(feeds, Model, this);
            FeedsHost.Children.Add(feedsView);
        }
        TransfersTab.IsChecked = false;
        FeedsTab.IsChecked = true;
        TransfersBody.Visibility = Visibility.Collapsed;
        FeedsHost.Visibility = Visibility.Visible;
        TransferCommands.Visibility = Visibility.Collapsed;
        FeedCommands.Visibility = Visibility.Visible;
        TabBarUnder(FeedsTab);
        SearchBox.PlaceholderText = S.T("win.searchFeeds");
        SearchBox.Text = feeds.Search;
        _ = feeds.Load();
        // The feeds are the engine's own, asked by it on their clock: the tab just keeps up.
        if (feedsTimer == null)
        {
            feedsTimer = Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread().CreateTimer();
            feedsTimer.Interval = TimeSpan.FromSeconds(5);
            feedsTimer.Tick += (_, _) => _ = feeds.Load();
        }
        feedsTimer.Start();
    }

    /// <summary>The brass bar under the chosen tab.</summary>
    private void TabBarUnder(ToggleButton tab)
    {
        ScreenBarHost.Margin = new Thickness(tab == TransfersTab ? 0 : TransfersTab.ActualWidth + 4, 0, 0, 0);
        ScreenBarHost.Width = tab.ActualWidth;
    }

    private async void OnAddFeed(object sender, RoutedEventArgs e)
    {
        feeds ??= new Feeds(Model);
        if (await AskText(S.T("feeds.add"), "", S.T("feeds.address")) is { Length: > 0 } url) await feeds.AddFeed(url);
    }

    private void OnRules(object sender, RoutedEventArgs e) => ShowRules();

    public async void ShowRules()
    {
        feeds ??= new Feeds(Model);
        await feeds.Load();
        ShowPage(new RulesPage(feeds, Model, this, ClosePage));
    }

    private void OnFeedsRefresh(object sender, RoutedEventArgs e) => _ = feeds?.Refresh();
    private void OnFeedsRead(object sender, RoutedEventArgs e) => _ = feeds?.ReadAll();

    /// <summary>A line of text typed in Windows' dialog; null when it was let be.</summary>
    public async Task<string?> AskText(string title, string start, string? label = null, bool lines = false)
    {
        await loaded.Task;
        await dialogs.WaitAsync();
        try
        {
            var box = new TextBox { Text = start, Width = 400, Header = label, AcceptsReturn = lines, Height = lines ? 160 : double.NaN, TextWrapping = TextWrapping.NoWrap };
            var dialog = new ContentDialog
            {
                XamlRoot = Root.XamlRoot, Title = title, Content = box, RequestedTheme = ElementTheme.Dark,
                PrimaryButtonText = S.T("win.done"), CloseButtonText = S.T("common.cancel"), DefaultButton = ContentDialogButton.Primary,
            };
            return await dialog.ShowAsync() == ContentDialogResult.Primary ? box.Text.Trim() : null;
        }
        finally { dialogs.Release(); }
    }

    // --- Adding -------------------------------------------------------------------------------

    private IntPtr Hwnd => WinRT.Interop.WindowNative.GetWindowHandle(this);

    /// <summary>One dialog at a time (WinUI shows one on a window and refuses a second): torrents
    /// handed over together are added one after another, and a link that comes while a question
    /// is open waits for it.</summary>
    private static readonly SemaphoreSlim dialogs = new(1, 1);

    /// <summary>A dialog of a question, in its turn among the others.</summary>
    public static async Task<ContentDialogResult> Present(ContentDialog dialog)
    {
        await dialogs.WaitAsync();
        try { return await dialog.ShowAsync(); }
        finally { dialogs.Release(); }
    }

    /// <summary>The window is laid out: a dialog has somewhere to open (links handed over at
    /// the start come before that).</summary>
    private readonly TaskCompletionSource loaded = new();

    /// <summary>The add dialog on a flow; it looks at its source at once if it has one.</summary>
    public async Task ShowAdd(AddFlow flow)
    {
        await loaded.Task;
        await dialogs.WaitAsync();
        try
        {
            var dialog = new AddDialog(flow, Model, Hwnd) { XamlRoot = Root.XamlRoot };
            var showing = dialog.ShowAsync();
            if (flow.Looking) await flow.Look();
            if (launch.Commit && flow.CanAdd)
            {
                // CI's --commit: the photograph of the dialog is taken, then Add is pressed.
                await Task.Delay(6000);
                if (await flow.Commit()) dialog.Hide();
            }
            await showing;
        }
        finally { dialogs.Release(); }
    }

    /// <summary>"Add torrent": a .torrent file from Windows' picker.</summary>
    private async void OnAdd(object sender, RoutedEventArgs e)
    {
        if (await AddDialog.PickTorrent(Hwnd, S) is { } path)
            await ShowAdd(new AddFlow(Model, Source.FilePath(path)));
    }

    /// <summary>"Magnet link": the dialog asks for one; a magnet link on the clipboard is
    /// looked at straight away.</summary>
    private async void OnMagnet(object sender, RoutedEventArgs e)
    {
        var flow = new AddFlow(Model);
        try
        {
            var clip = Clipboard.GetContent();
            if (clip.Contains(StandardDataFormats.Text) && (await clip.GetTextAsync()).Trim() is var text && text.StartsWith("magnet:", StringComparison.OrdinalIgnoreCase))
                flow = new AddFlow(Model, Source.Link(text)) { Link = text };
        }
        catch (Exception ex) when (ex is System.Runtime.InteropServices.COMException or UnauthorizedAccessException) { }
        await ShowAdd(flow);
    }
    private void OnLimits(object sender, RoutedEventArgs e) => LimitsFlyout(FlyoutPlacementMode.BottomEdgeAlignedRight).ShowAt(LimitsButton);
    private void OnSettings(object sender, RoutedEventArgs e) => ShowSettings();

    // --- Pages in place of the list ------------------------------------------------------------

    /// <summary>A page over the list (the settings, the rules), with its way back.</summary>
    private void ShowPage(UIElement page)
    {
        PageHost.Children.Clear();
        PageHost.Children.Add(page);
        PageHost.Visibility = Visibility.Visible;
    }

    private void ClosePage()
    {
        PageHost.Visibility = Visibility.Collapsed;
        PageHost.Children.Clear();
        List.Focus(FocusState.Programmatic);
    }

    public void ShowSettings(string? section = null)
    {
        var page = new SettingsPage(Model, Hwnd, ClosePage);
        ShowPage(page);
        if (section != null) page.Open(section);
    }

    // --- The inspector's tabs -----------------------------------------------------------------

    private void OnInspectorTab(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: string tab }) ShowTab(tab);
    }

    private void ShowTab(string tab)
    {
        var tabs = new (ToggleButton Button, FrameworkElement Page, string Key)[]
        {
            (FilesTab, FilesPage, "files"), (PeersTab, PeersPage, "peers"), (TrackersTab, TrackersPage, "trackers"), (InfoTab, InfoPage, "info"),
        };
        foreach (var (button, page, key) in tabs)
        {
            button.IsChecked = key == tab;
            page.Visibility = key == tab ? Visibility.Visible : Visibility.Collapsed;
        }
        // The brass bar under the chosen tab, once it has been laid out.
        var chosen = tabs.First(t => t.Key == tab).Button;
        void Place()
        {
            var x = chosen.TransformToVisual((UIElement)TabBar.Parent).TransformPoint(new Windows.Foundation.Point(0, 0)).X;
            TabBarAt.X = x + (chosen.ActualWidth - TabBar.Width) / 2;
        }
        if (chosen.ActualWidth > 0) Place();
        else chosen.Loaded += (_, _) => Place();
    }

    /// <summary>A file opened with a double click, if it is of a kind that is opened from here.</summary>
    private void OnFileOpen(object sender, DoubleTappedRoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: FileRow file } && Model.Focus is { } id) Model.OpenPlace(id, file.Path);
    }

    /// <summary>A file's priority from its context menu.</summary>
    private void OnFileMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: FileRow file } at || Model.Focus is not { } id) return;
        var menu = new MenuFlyout();
        foreach (var p in new Priority?[] { Priority.High, Priority.Normal, Priority.Low, null })
        {
            var item = new RadioMenuFlyoutItem
            {
                Text = p is { } q ? S.T("priority." + q.ToString().ToLowerInvariant()) : S.T("mac.skip"),
                GroupName = "file",
                IsChecked = p == null ? !file.Included : file.Included && file.Entry.Priority == p,
            };
            item.Click += (_, _) => Model.SetFile(id, file.Entry, p);
            menu.Items.Add(item);
        }
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(Item(S.T("files.open"), "\uE8E5", () => Model.OpenPlace(id, file.Path)));
        if (file.Entry.Kind != null) menu.Items.Add(Item(S.T("action.streamFile", ("name", file.Name)), "\uE8C8", () => Model.CopyStream(id, file.Index)));
        
        menu.Items.Add(Item(S.T("action.reveal"), "", () => Model.Reveal(id, file.Path)));
        menu.Items.Add(Item(S.T("files.copyName"), "", () => Copy(file.Name)));
        menu.ShowAt(at, e.GetPosition(at));
    }

    public static Windows.UI.Text.TextDecorations Struck(bool on) =>
        on ? Windows.UI.Text.TextDecorations.Strikethrough : Windows.UI.Text.TextDecorations.None;

    public static Brush TrackerBrush(bool working, bool failed) =>
        Look.Brush(working ? Look.Patina : failed ? Look.Alarm : Look.MistDim);

    // --- What the system hands over -------------------------------------------------------------

    private void OnDragOver(object sender, DragEventArgs e)
    {
        if (e.DataView.Contains(StandardDataFormats.StorageItems) || e.DataView.Contains(StandardDataFormats.Text))
        {
            e.AcceptedOperation = DataPackageOperation.Copy;
            e.DragUIOverride.Caption = S.T("list.drop");
        }
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        var items = new List<string>();
        if (e.DataView.Contains(StandardDataFormats.StorageItems))
            items.AddRange((await e.DataView.GetStorageItemsAsync()).OfType<StorageFile>().Select(f => f.Path));
        else if (e.DataView.Contains(StandardDataFormats.Text))
            items.Add(await e.DataView.GetTextAsync());
        await Open(items, null);
    }

    /// <summary>Magnet links and .torrent files to add: from this start's arguments, a later
    /// start's, or a drop. Read by the engine as a stranger's link is read.</summary>
    public async Task Open(IReadOnlyList<string> items, string? folder)
    {
        var sources = await Model.Incoming(items, folder);
        if (sources.Count == 0) return;
        Activate();
        foreach (var source in sources) await ShowAdd(new AddFlow(Model, source));
    }
}

/// <summary>A torrent's name with its category right after it: the name gives way (an
/// ellipsis) so that the category always shows.</summary>
public sealed partial class NameLine : Panel
{
    private const double Gap = 9;

    protected override Windows.Foundation.Size MeasureOverride(Windows.Foundation.Size available)
    {
        if (Children.Count < 2) return new();
        var cat = Children[1];
        cat.Measure(new(double.PositiveInfinity, available.Height));
        var room = Math.Max(0, available.Width - cat.DesiredSize.Width - Gap);
        Children[0].Measure(new(room, available.Height));
        return new(Math.Min(available.Width, Children[0].DesiredSize.Width + Gap + cat.DesiredSize.Width),
            Math.Max(Children[0].DesiredSize.Height, cat.DesiredSize.Height));
    }

    protected override Windows.Foundation.Size ArrangeOverride(Windows.Foundation.Size final)
    {
        if (Children.Count < 2) return final;
        var name = Children[0];
        var cat = Children[1];
        var h = Math.Max(name.DesiredSize.Height, cat.DesiredSize.Height);
        name.Arrange(new(0, 0, name.DesiredSize.Width, h));
        // On the name's baseline: a little lower for its smaller size.
        cat.Arrange(new(name.DesiredSize.Width + Gap, 1.5, cat.DesiredSize.Width, h));
        return final;
    }
}

/// <summary>A priority as three cells lit to its height: one for normal, three for high, none
/// for a file left out.</summary>
public sealed partial class PriorityCells : StackPanel
{
    public static readonly DependencyProperty LevelProperty = DependencyProperty.Register(
        nameof(Level), typeof(int), typeof(PriorityCells), new PropertyMetadata(0, (d, _) => ((PriorityCells)d).Draw()));

    public int Level
    {
        get => (int)GetValue(LevelProperty);
        set => SetValue(LevelProperty, value);
    }

    public PriorityCells()
    {
        Orientation = Orientation.Horizontal;
        Spacing = 2;
        for (var i = 0; i < 3; i++)
            Children.Add(new Microsoft.UI.Xaml.Shapes.Rectangle { Width = 6, Height = 11, RadiusX = 1.5, RadiusY = 1.5 });
        Draw();
    }

    private void Draw()
    {
        for (var i = 0; i < Children.Count; i++)
            ((Microsoft.UI.Xaml.Shapes.Rectangle)Children[i]).Fill = Look.Brush(i < Level ? Look.Porcelain : Color.FromArgb(0x1F, 255, 255, 255));
    }
}
