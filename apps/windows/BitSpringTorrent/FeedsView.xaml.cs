using System.ComponentModel;
using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.ApplicationModel.DataTransfer;

namespace BitSpringTorrent;

/// <summary>The window's second tab: the feeds, their entries, the one picked.</summary>
public sealed partial class FeedsView : UserControl
{
    public Feeds Feeds { get; }
    private readonly AppModel model;
    private readonly MainWindow window;
    private Strings S => model.S;

    /// <summary>"Added", for an entry's row (the rows bind to it).</summary>
    public static string AddedWord { get; private set; } = "";

    public FeedsView(Feeds feeds, AppModel model, MainWindow window)
    {
        Feeds = feeds;
        this.model = model;
        this.window = window;
        AddedWord = model.S.T("feeds.isAdded");
        InitializeComponent();
        HeadTitle.Text = S.T("win.feedTitle");
        HeadFeed.Text = S.T("win.feed");
        HeadSize.Text = S.T("mac.col.size");
        HeadWhen.Text = S.T("win.when");
        DownloadButton.Content = S.T("feeds.downloadShort");
        PageButton.Content = S.T("feeds.openPage");
        Feeds.PropertyChanged += OnFeeds;
        Loaded += (_, _) =>
        {
            if (FeedList.SelectedIndex < 0 && Feeds.Lines.Count > 0) FeedList.SelectedIndex = 0;
            ShowEntry();
        };
    }

    public static Brush FeedBrush(bool failed) => Look.Brush(failed ? Look.Alarm : Look.Mist);

    private void OnFeeds(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(Core.Feeds.Entry) or nameof(Core.Feeds.Taker)) ShowEntry();
    }

    /// <summary>The entry the card shows; its row is changed in place (read, added) when the
    /// feeds come again, and the card follows it.</summary>
    private Core.EntryRow? shown;

    private bool redraw;

    /// <summary>A row's update changes several of its fields: the card is drawn once after them.</summary>
    private void OnShownChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (redraw) return;
        redraw = true;
        DispatcherQueue.TryEnqueue(() =>
        {
            redraw = false;
            ShowEntry();
        });
    }

    private void ShowEntry()
    {
        TakerBox.Visibility = Feeds.Taker.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (!ReferenceEquals(shown, Feeds.Entry))
        {
            if (shown != null) shown.PropertyChanged -= OnShownChanged;
            shown = Feeds.Entry;
            if (shown != null) shown.PropertyChanged += OnShownChanged;
        }
        if (Feeds.Entry is not { } e) return;
        if (EntryList.SelectedItem != e) EntryList.SelectedItem = e;
        var i = e.Item;
        StateLine.Text = S.T(e.Added ? "feeds.isAdded" : e.Read ? "feeds.isRead" : "feeds.isNew");
        StateLine.Foreground = Look.Brush(e.Added ? Look.Patina : e.Read ? Look.Mist : Look.Brass);
        EntryTitle.Text = e.Title;
        Facts.Children.Clear();
        Facts.RowDefinitions.Clear();
        void Fact(string label, string value)
        {
            if (value.Length == 0) return;
            var row = Facts.RowDefinitions.Count;
            Facts.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            var l = new TextBlock { Text = label, FontSize = 13, Foreground = Look.Brush(Look.MistDim) };
            var v = new TextBlock { Text = value, FontSize = 13, TextWrapping = TextWrapping.Wrap };
            Grid.SetRow(l, row);
            Grid.SetRow(v, row);
            Grid.SetColumn(v, 1);
            Facts.Children.Add(l);
            Facts.Children.Add(v);
        }
        Fact(S.T("win.feed"), e.FeedName);
        Fact(S.T("win.published"), e.When);
        Fact(S.T("mac.col.size"), e.Size);
        var magnet = i.Torrent?.StartsWith("magnet:", StringComparison.OrdinalIgnoreCase) == true;
        Fact(S.T("win.gives"), i.Torrent == null ? S.T("feeds.nothing") : magnet ? S.T("win.givesMagnet") : S.T("win.givesFile"));
        DownloadButton.IsEnabled = i.Torrent != null;
        CopyButton.Content = S.T(magnet ? "feeds.copyMagnet" : "feeds.copyLink");
        CopyButton.Visibility = i.Torrent != null ? Visibility.Visible : Visibility.Collapsed;
        PageButton.Visibility = i.Page != null ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnFeed(object sender, SelectionChangedEventArgs e)
    {
        if (FeedList.SelectedItem is FeedLine l) Feeds.Chosen = l.Url;
    }

    private void OnEntry(object sender, SelectionChangedEventArgs e)
    {
        if (EntryList.SelectedItem is EntryRow r && r != Feeds.Entry) Feeds.Entry = r;
    }

    private void OnEntryOpen(object sender, DoubleTappedRoutedEventArgs e) => Download();

    private void OnDownload(object sender, RoutedEventArgs e) => Download();

    private void Download()
    {
        if (Feeds.Entry is { } r && Feeds.Download(r) is { } flow) _ = window.ShowAdd(flow);
    }

    private void OnCopy(object sender, RoutedEventArgs e)
    {
        if (Feeds.Entry?.Item.Torrent is not { } t) return;
        var data = new DataPackage();
        data.SetText(t);
        Clipboard.SetContent(data);
    }

    private async void OnPage(object sender, RoutedEventArgs e)
    {
        // Only the web's own addresses are opened: a feed is a stranger's text.
        if (Feeds.Entry?.Item.Page is { } page && Uri.TryCreate(page, UriKind.Absolute, out var uri) && uri.Scheme is "http" or "https")
            await Windows.System.Launcher.LaunchUriAsync(uri);
    }

    private void OnEntryMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is not EntryRow row) return;
        Feeds.Entry = row;
        var menu = new MenuFlyout();
        menu.Items.Add(Item(S.T("feeds.downloadShort"), Download));
        if (row.New) menu.Items.Add(Item(S.T("feeds.markRead"), () => _ = Feeds.MarkRead(row)));
        if (row.Item.Torrent != null) menu.Items.Add(Item(CopyButton.Content as string ?? "", () => OnCopy(this, new RoutedEventArgs())));
        menu.ShowAt(sender as UIElement, e.GetPosition(sender as UIElement));
    }

    private void OnFeedMenu(object sender, RightTappedRoutedEventArgs e)
    {
        if ((e.OriginalSource as FrameworkElement)?.DataContext is not FeedLine { Url.Length: > 0 } line) return;
        var feed = Feeds.View.Feeds.FirstOrDefault(f => f.Url == line.Url);
        var menu = new MenuFlyout();
        menu.Items.Add(Item(S.T("feeds.refresh"), () => { Feeds.Chosen = line.Url; _ = Feeds.Refresh(); }));
        menu.Items.Add(Item(S.T("feeds.rename"), async () =>
        {
            if (await window.AskText(S.T("feeds.rename"), line.Name) is { Length: > 0 } name) await Feeds.RenameFeed(line.Url, name);
        }));
        if (feed?.Named == true) menu.Items.Add(Item(S.T("feeds.ownName"), () => _ = Feeds.RenameFeed(line.Url, null)));
        menu.Items.Add(Item(S.T("feeds.copyAddress"), () =>
        {
            var data = new DataPackage();
            data.SetText(line.Url);
            Clipboard.SetContent(data);
        }));
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(Item(S.T("feeds.remove"), () => _ = Feeds.RemoveFeed(line.Url)));
        menu.ShowAt(sender as UIElement, e.GetPosition(sender as UIElement));
    }

    private static MenuFlyoutItem Item(string text, Action act)
    {
        var item = new MenuFlyoutItem { Text = text };
        item.Click += (_, _) => act();
        return item;
    }
}
