using System.ComponentModel;
using BitSpringTorrent.Core;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Storage.Pickers;

namespace BitSpringTorrent;

/// <summary>The settings, as a page of the window: every one the engine has, in the sections of
/// the web interface's, as cards. A change holds at once (the network's after a restart).</summary>
public sealed partial class SettingsPage : UserControl
{
    private readonly AppModel model;
    private readonly IntPtr window;
    private readonly Action back;
    private Strings S => model.S;
    private string section = "general";

    private static readonly (string Key, string Glyph, string Word)[] All =
    [
        ("general", "", "settings.general"),
        ("downloads", "", "settings.downloads"),
        ("speed", "", "settings.speedTab"),
        ("seeding", "", "settings.seeding"),
        ("network", "", "settings.network"),
        ("watch", "", "watch.title"),
        ("categories", "", "category.title"),
    ];

    public SettingsPage(AppModel model, IntPtr window, Action back)
    {
        this.model = model;
        this.window = window;
        this.back = back;
        InitializeComponent();
        TitleWord.Text = S.T("settings.title");
        ToolTipService.SetToolTip(BackButton, S.T("common.back"));
        foreach (var (key, glyph, word) in All)
        {
            var line = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 14 };
            line.Children.Add(new FontIcon { Glyph = glyph, FontSize = 16 });
            line.Children.Add(new TextBlock { Text = S.T(word), VerticalAlignment = VerticalAlignment.Center });
            Sections.Items.Add(new ListViewItem { Content = line, Tag = key });
        }
        Sections.SelectedIndex = 0;
        // The model outlives the page: it is followed only while the page is in the window.
        Loaded += (_, _) =>
        {
            model.PropertyChanged -= OnModel;
            model.PropertyChanged += OnModel;
            // Settings that came while it was not followed yet.
            Draw();
        };
        Unloaded += (_, _) => model.PropertyChanged -= OnModel;
    }

    /// <summary>A section to open at, for screenshots: one of the keys above.</summary>
    public void Open(string key)
    {
        var i = Array.FindIndex(All, a => a.Key == key);
        if (i >= 0) Sections.SelectedIndex = i;
    }

    private void OnModel(object? sender, PropertyChangedEventArgs e)
    {
        // The settings came back changed (or the categories did): drawn again, unless a box
        // is being typed in.
        if (e.PropertyName is nameof(AppModel.Settings) or nameof(AppModel.RestartPending) && FocusManager.GetFocusedElement(XamlRoot) is not (TextBox or NumberBox))
            Draw();
        // What the list of addresses came to is said as it comes, with nothing drawn again.
        if (e.PropertyName == nameof(AppModel.KeptOut)) ShowKeptOut();
    }

    private void OnBack(object sender, RoutedEventArgs e) => back();

    private void OnSection(object sender, SelectionChangedEventArgs e)
    {
        if (Sections.SelectedItem is ListViewItem { Tag: string key })
        {
            section = key;
            Draw();
        }
    }

    // --- The cards ---------------------------------------------------------------------------

    private void Draw()
    {
        Body.Children.Clear();
        keptOutWords = null;
        if (model.Settings is not { } s) return;
        var title = All.First(a => a.Key == section).Word;
        Body.Children.Add(new TextBlock { Text = S.T(title), FontFamily = Font("FiguresBold"), FontSize = 28, Margin = new Thickness(0, 6, 0, 12) });
        switch (section)
        {
            case "general": General(s); break;
            case "downloads": Downloads(s); break;
            case "speed": Speed(s); break;
            case "seeding": Seeding(s); break;
            case "network": Network(s); break;
            case "watch": Watch(s); break;
            case "categories": Categories(s); break;
        }
    }

    private static FontFamily Font(string key) => (FontFamily)Application.Current.Resources[key];

    /// <summary>A card: a glyph, a title and what it does, and its control at the right.</summary>
    private Border Card(string glyph, string title, string? hint, UIElement? end, UIElement? below = null)
    {
        var grid = new Grid { ColumnSpacing = 16, MinHeight = 44 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition());
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.Children.Add(new FontIcon { Glyph = glyph, FontSize = 18, VerticalAlignment = VerticalAlignment.Center });
        var words = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Spacing = 2 };
        words.Children.Add(new TextBlock { Text = title, TextWrapping = TextWrapping.Wrap });
        if (!string.IsNullOrEmpty(hint))
            words.Children.Add(new TextBlock { Text = hint, FontSize = 12.5, Foreground = Look.Brush(Look.Mist), TextWrapping = TextWrapping.Wrap });
        Grid.SetColumn(words, 1);
        grid.Children.Add(words);
        if (end is FrameworkElement fe)
        {
            fe.VerticalAlignment = VerticalAlignment.Center;
            Grid.SetColumn(fe, 2);
            grid.Children.Add(fe);
        }
        var inside = new StackPanel { Spacing = 10 };
        inside.Children.Add(grid);
        if (below != null) inside.Children.Add(below);
        return new Border
        {
            Child = inside,
            Padding = new Thickness(16, 12, 16, 12),
            CornerRadius = new CornerRadius(6),
            Background = Look.Brush(Windows.UI.Color.FromArgb(0x0B, 255, 255, 255)),
            BorderBrush = Look.Brush(Windows.UI.Color.FromArgb(0x10, 255, 255, 255)),
            BorderThickness = new Thickness(1),
        };
    }

    private void Add(UIElement e) => Body.Children.Add(e);

    private void Group(string title) =>
        Add(new TextBlock { Text = title, FontWeight = FontWeights.SemiBold, FontSize = 15, Margin = new Thickness(0, 18, 0, 6) });

    private void Note(string text) =>
        Add(new TextBlock { Text = text, FontSize = 13, Foreground = Look.Brush(Look.Mist), TextWrapping = TextWrapping.Wrap, Margin = new Thickness(0, 0, 0, 10) });

    private ToggleSwitch Switch(bool on, Func<Settings, bool, Settings> set)
    {
        var sw = new ToggleSwitch { IsOn = on, MinWidth = 0, OnContent = S.T("win.on"), OffContent = S.T("win.off") };
        sw.Toggled += (_, _) => model.Change(st => set(st, sw.IsOn));
        return sw;
    }

    /// <summary>A number, saved when the box is left; empty is "none" (null).</summary>
    private NumberBox Number(double? value, double min, double max, string empty, Func<Settings, double?, Settings> set, int digits = 0)
    {
        var box = new NumberBox
        {
            Value = value ?? double.NaN, Minimum = min, Maximum = max, Width = 150, PlaceholderText = empty,
            SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Compact, ValidationMode = NumberBoxValidationMode.InvalidInputOverwritten,
            NumberFormatter = new Windows.Globalization.NumberFormatting.DecimalFormatter { FractionDigits = digits, IsGrouped = false },
        };
        box.ValueChanged += (_, a) =>
        {
            var v = double.IsNaN(a.NewValue) ? (double?)null : a.NewValue;
            model.Change(st => set(st, v));
        };
        return box;
    }

    /// <summary>Lines typed one under another, saved when the box is left. With
    /// <paramref name="tiers"/> an empty line between two stays (the tiers of trackers).</summary>
    private TextBox LinesBox(IReadOnlyList<string> lines, string placeholder, bool tiers, Func<Settings, List<string>, Settings> set)
    {
        var box = new TextBox
        {
            Text = string.Join("\r", lines), AcceptsReturn = true, TextWrapping = TextWrapping.NoWrap,
            MinHeight = 84, MaxHeight = 200, PlaceholderText = placeholder, IsSpellCheckEnabled = false,
        };
        ScrollViewer.SetVerticalScrollBarVisibility(box, ScrollBarVisibility.Auto);
        box.LostFocus += (_, _) => model.Change(st => set(st, Format.Lines(box.Text, tiers)));
        return box;
    }

    /// <summary>One of a few, by the engine's names for them; their words are under
    /// <paramref name="words"/>. A name this app does not know shows as nothing chosen.</summary>
    private ComboBox Choice(string value, string[] names, string words, Func<Settings, string, Settings> set)
    {
        var box = new ComboBox { MinWidth = 280 };
        foreach (var n in names) box.Items.Add(S.T($"{words}.{n}"));
        box.SelectedIndex = Array.IndexOf(names, value);
        box.SelectionChanged += (_, _) =>
        {
            if (box.SelectedIndex >= 0) model.Change(st => set(st, names[box.SelectedIndex]));
        };
        return box;
    }

    private Button Button(string text, Action act, bool accent = false)
    {
        var b = new Button { Content = text };
        if (accent) b.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
        b.Click += (_, _) => act();
        return b;
    }

    private async Task<string?> PickFolder()
    {
        var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.Downloads };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        return (await picker.PickSingleFolderAsync())?.Path;
    }

    private void RestartNote()
    {
        Add(new InfoBar
        {
            IsOpen = true, IsClosable = false, Severity = model.RestartPending ? InfoBarSeverity.Warning : InfoBarSeverity.Informational,
            Message = S.T(model.RestartPending ? "settings.restartPending" : "settings.restartNote"), Margin = new Thickness(0, 0, 0, 12),
        });
    }

    // --- The sections ------------------------------------------------------------------------

    private void General(Settings s)
    {
        var languages = new ComboBox { MinWidth = 200 };
        var codes = new[] { "", "en", "ru" };
        languages.Items.Add(S.T("settings.systemLanguage"));
        languages.Items.Add("English");
        languages.Items.Add("Русский");
        languages.SelectedIndex = Math.Max(0, Array.IndexOf(codes, AppPreferences.Language ?? ""));
        languages.SelectionChanged += (_, _) =>
        {
            AppPreferences.Language = codes[languages.SelectedIndex] is { Length: > 0 } c ? c : null;
            model.Say(S.T("win.languageNext"));
        };
        Add(Card("", S.T("settings.language"), null, languages));

        var player = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        player.Children.Add(Button(S.T("settings.choose"), async () =>
        {
            var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.ComputerFolder };
            picker.FileTypeFilter.Add(".exe");
            WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
            if (await picker.PickSingleFileAsync() is { } file) model.Change(st => st with { VideoPlayer = file.Path });
        }));
        if (s.VideoPlayer != null) player.Children.Add(Button(S.T("settings.auto"), () => model.Change(st => st with { VideoPlayer = null })));
        Add(Card("", S.T("settings.player"), s.VideoPlayer ?? S.T("settings.playerAuto"), player));
        // Which program opens magnet links and .torrent files is the person's to choose, in Windows.
        Add(Card("\uE71B", S.T("win.openWith"), S.T("win.openWithHint"),
            Button(S.T("win.openWithDo"), async () => await Windows.System.Launcher.LaunchUriAsync(FileTypes.DefaultAppsPage))));
    }

    private void Downloads(Settings s)
    {
        Add(Card("", S.T("settings.folder"), s.DownloadFolder, Button(S.T("settings.choose"), async () =>
        {
            if (await PickFolder() is { } f) model.Change(st => st with { DownloadFolder = f });
        })));
        Group(S.T("settings.disk"));
        // Windows fills a file with zeros up to where it is written, which is said here.
        Add(Card("\uEDA2", S.T("settings.preallocate"), $"{S.T("settings.preallocateHint")} {S.T("settings.preallocateWindows")} {S.T("settings.afterRestart")}",
            Switch(s.Preallocate, (st, on) => st with { Preallocate = on })));
        Add(Card("\uE8AC", S.T("settings.markUnfinished"), $"{S.T("settings.markUnfinishedHint")} {S.T("settings.afterRestart")}",
            Switch(s.MarkUnfinished, (st, on) => st with { MarkUnfinished = on })));
        Add(Card("\uE711", S.T("settings.skippedNames"), S.T("settings.skippedNamesHint"), null,
            LinesBox(s.SkippedNames, "*.lnk", false, (st, lines) => st with { SkippedNames = lines })));
        if (s.RecentFolders.Count > 0)
        {
            Group(S.T("add.recent"));
            foreach (var folder in s.RecentFolders)
            {
                var forget = new Button { Content = new FontIcon { Glyph = "", FontSize = 12 }, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0) };
                ToolTipService.SetToolTip(forget, S.T("add.forgetRecent"));
                forget.Click += (_, _) => model.ForgetFolders(folder);
                Add(Card("", folder, null, forget));
            }
            Add(new HyperlinkButton { Content = S.T("add.forgetRecent"), Margin = new Thickness(0, 4, 0, 0) }.With(h => h.Click += (_, _) => model.ForgetFolders(null)));
        }
    }

    private void Speed(Settings s)
    {
        Note(S.T("settings.limitsNote"));
        Group(S.T("limit.usual"));
        Add(Card("", S.T("limit.down"), null, Scale(s.DownloadLimit, (st, v) => st with { DownloadLimit = v }, Look.Brass)));
        Add(Card("", S.T("limit.up"), null, Scale(s.UploadLimit, (st, v) => st with { UploadLimit = v }, Look.Patina)));
        Group(S.T("limit.second"));
        Add(Card("", S.T("limit.down"), null, Scale(s.AltDownloadLimit, (st, v) => st with { AltDownloadLimit = v }, Look.Brass)));
        Add(Card("", S.T("limit.up"), null, Scale(s.AltUploadLimit, (st, v) => st with { AltUploadLimit = v }, Look.Patina)));
        Add(Card("", S.T("mac.byClock"), S.T("settings.secondNote"), Switch(s.AltSchedule.On, (st, on) => st with { AltSchedule = st.AltSchedule with { On = on } })));
        Group(S.T("settings.queue"));
        Add(Card("", S.T("settings.active"), S.T("settings.activeHint"),
            Number(s.ActiveDownloads, 1, 100, S.T("settings.activeAll"), (st, v) => st with { ActiveDownloads = v is { } n ? (int)n : null })));
        Add(Card("\uE898", S.T("settings.activeUploads"), S.T("settings.activeUploadsHint"),
            Number(s.ActiveUploads, 1, 100, S.T("settings.activeAll"), (st, v) => st with { ActiveUploads = v is { } n ? (int)n : null })));
        Add(Card("\uE8CB", S.T("settings.activeTorrents"), S.T("settings.activeTorrentsHint"),
            Number(s.ActiveTorrents, 1, 1000, S.T("seed.noLimit"), (st, v) => st with { ActiveTorrents = v is { } n ? (int)n : null })));
        // Switched on, it is as the engine would have it: under 2 KiB/s for a minute.
        Add(Card("\uEC48", S.T("settings.slow"), S.T("settings.slowHint"),
            Switch(s.Slow != null, (st, on) => st with { Slow = on ? st.Slow ?? new Slow() : null })));
        if (s.Slow is { } slow)
        {
            Add(Card("\uE896", S.T("settings.slowDownload"), null, Number(slow.Download / 1024.0, 0, 1_000_000, "2",
                (st, v) => st.Slow is { } was && v is { } k ? st with { Slow = was with { Download = (uint)(k * 1024) } } : st, 1)));
            Add(Card("\uE898", S.T("settings.slowUpload"), null, Number(slow.Upload / 1024.0, 0, 1_000_000, "2",
                (st, v) => st.Slow is { } was && v is { } k ? st with { Slow = was with { Upload = (uint)(k * 1024) } } : st, 1)));
            Add(Card("\uE916", S.T("settings.slowSecs"), null, Number(slow.Secs, 1, 86_400, "60",
                (st, v) => st.Slow is { } was && v is { } secs ? st with { Slow = was with { Secs = (uint)secs } } : st)));
        }
    }

    /// <summary>A limit on the scale of round values, its value beside it.</summary>
    private StackPanel Scale(uint? limit, Func<Settings, uint?, Settings> set, Windows.UI.Color tone)
    {
        var value = new TextBlock { Width = 90, TextAlignment = TextAlignment.Right, FontFamily = Font("FiguresBold"), FontSize = 15, Foreground = Look.Brush(tone), VerticalAlignment = VerticalAlignment.Center };
        var slider = new Slider { Width = 220, Minimum = 0, Maximum = Limits.Steps.Length, StepFrequency = 1, Value = Limits.Index(limit), IsThumbToolTipEnabled = false, VerticalAlignment = VerticalAlignment.Center };
        slider.Resources["SliderTrackValueFill"] = Look.Brush(tone);
        slider.Resources["SliderThumbBackground"] = Look.Brush(tone);
        value.Text = Limits.Text(limit, S);
        var timer = Microsoft.UI.Dispatching.DispatcherQueue.GetForCurrentThread().CreateTimer();
        timer.Interval = TimeSpan.FromMilliseconds(500);
        timer.IsRepeating = false;
        timer.Tick += (_, _) => model.Change(st => set(st, Limits.Value((int)slider.Value)));
        slider.ValueChanged += (_, e) =>
        {
            value.Text = Limits.Text(Limits.Value((int)e.NewValue), S);
            timer.Stop();
            timer.Start();
        };
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12 };
        row.Children.Add(slider);
        row.Children.Add(value);
        return row;
    }

    private void Seeding(Settings s)
    {
        Note(S.T("settings.seedNote"));
        Add(Card("", S.T("settings.seedRatio"), null,
            Number(s.SeedRatio, 0, 100, S.T("seed.noLimit"), (st, v) => st with { SeedRatio = v is { } r ? (float)r : null }, 1)));
        Add(Card("", S.T("settings.seedMinutes"), null,
            Number(s.SeedMinutes, 1, 1_000_000, S.T("seed.noLimit"), (st, v) => st with { SeedMinutes = v is { } m ? (uint)m : null })));
        Add(Card("\uE916", S.T("settings.seedIdle"), S.T("settings.seedIdleHint"),
            Number(s.SeedIdleMinutes, 1, 1_000_000, S.T("seed.noLimit"), (st, v) => st with { SeedIdleMinutes = v is { } m ? (uint)m : null })));
        Add(Card("\uE8CB", S.T("settings.seededThen"), null,
            Choice(s.SeededThen, ["stop", "remove", "remove_with_files", "super_seed"], "settings.seededThen", (st, v) => st with { SeededThen = v })));
        // Files deleted with nobody asked: said for as long as it is chosen.
        if (s.SeededThen == "remove_with_files")
            Add(new InfoBar { IsOpen = true, IsClosable = false, Severity = InfoBarSeverity.Error, Message = S.T("settings.seededThenWarn"), Margin = new Thickness(0, 4, 0, 8) });
        Note(S.T("settings.seedOwnNote"));
    }

    private void Network(Settings s)
    {
        RestartNote();
        Add(Card("", S.T("settings.port"), null, Number(s.ListenPort, 1024, 65535, "51413", (st, v) => v is { } p ? st with { ListenPort = (ushort)p } : st)));
        Add(Card("", S.T("settings.upnp"), S.T("settings.upnpHint"), Switch(s.Upnp, (st, on) => st with { Upnp = on })));
        Add(Card("", S.T("settings.dht"), S.T("settings.dhtHint"), Switch(s.Dht, (st, on) => st with { Dht = on })));
        Add(Card("", S.T("settings.lsd"), S.T("settings.lsdHint"), Switch(s.LocalDiscovery, (st, on) => st with { LocalDiscovery = on })));
        Add(Card("", S.T("settings.utp"), S.T("settings.utpHint"), Switch(s.Utp, (st, on) => st with { Utp = on })));
        Add(Card("", S.T("settings.peers"), null,
            Number(s.PeersPerTorrent, 1, 10_000, S.T("settings.auto"), (st, v) => st with { PeersPerTorrent = v is { } n ? (int)n : null })));
        Add(Card("\uE716", S.T("settings.connections"), S.T("settings.connectionsHint"),
            Number(s.Connections, 1, 100_000, S.T("settings.auto"), (st, v) => st with { Connections = v is { } n ? (int)n : null })));
        Add(Card("\uE898", S.T("settings.uploadSlots"), S.T("settings.uploadSlotsHint"),
            Number(s.UploadSlots, 1, 1000, S.T("settings.auto"), (st, v) => st with { UploadSlots = v is { } n ? (int)n : null })));
        Add(Card("\uE898", S.T("settings.uploadSlotsAll"), S.T("settings.uploadSlotsAllHint"),
            Number(s.UploadSlotsAll, 1, 100_000, S.T("seed.noLimit"), (st, v) => st with { UploadSlotsAll = v is { } n ? (int)n : null })));
        // Windows takes the asking and marks nothing without a policy of its own, which is said here.
        Add(Card("\uE8EC", S.T("settings.dscp"), $"{S.T("settings.dscpHint")} {S.T("settings.dscpWindows")}",
            Number(s.Dscp, 0, 63, S.T("settings.dscpNone"), (st, v) => st with { Dscp = v is { } n ? (int)n : null })));
        var proxy = new TextBox { Text = s.Proxy ?? "", Width = 260, PlaceholderText = "socks5://host:port" };
        proxy.LostFocus += (_, _) =>
        {
            var v = proxy.Text.Trim();
            model.Change(st => st with { Proxy = v.Length == 0 ? null : v });
        };
        Add(Card("", S.T("settings.proxy"), S.T("settings.proxyHint"), proxy));
        // How trackers are asked: as all else, from here, or through a proxy of their own,
        // whose address is said to the engine once it is typed.
        string[] ways = ["same", "direct", "own"];
        var via = Format.TrackersVia(s.ProxyTrackers);
        var theirs = new TextBox
        {
            Text = via == "own" ? s.ProxyTrackers!.Trim() : "", Width = 260, PlaceholderText = "socks5://host:port",
            Header = S.T("settings.proxyTrackersAddress"), HorizontalAlignment = HorizontalAlignment.Right,
            Visibility = via == "own" ? Visibility.Visible : Visibility.Collapsed,
        };
        var how = new ComboBox { MinWidth = 280 };
        foreach (var name in ways) how.Items.Add(S.T($"settings.proxyTrackers.{name}"));
        how.SelectedIndex = Array.IndexOf(ways, via);
        void Say()
        {
            var way = how.SelectedIndex >= 0 ? ways[how.SelectedIndex] : "same";
            var address = theirs.Text;
            model.Change(st => st with { ProxyTrackers = Format.ProxyTrackers(way, address, st.ProxyTrackers) });
        }
        how.SelectionChanged += (_, _) =>
        {
            theirs.Visibility = how.SelectedIndex == 2 ? Visibility.Visible : Visibility.Collapsed;
            Say();
        };
        theirs.LostFocus += (_, _) => Say();
        Add(Card("\uE71B", S.T("settings.proxyTrackers"), S.T("settings.proxyTrackersHint"), how, theirs));
        var network = new TextBox { Text = s.Network ?? "", Width = 260, PlaceholderText = "Wi-Fi, Ethernet 2" };
        network.LostFocus += (_, _) =>
        {
            var v = network.Text.Trim();
            model.Change(st => st with { Network = v.Length == 0 ? null : v });
        };
        Add(Card("", S.T("settings.network"), S.T("settings.networkHint"), network));
        Group(S.T("details.trackers"));
        Add(Card("", S.T("settings.everyTier"), S.T("settings.everyTierHint"), Switch(s.AnnounceEveryTier, (st, on) => st with { AnnounceEveryTier = on })));
        Add(Card("", S.T("settings.everyTracker"), S.T("settings.everyTrackerHint"), Switch(s.AnnounceEveryTracker, (st, on) => st with { AnnounceEveryTracker = on })));
        Add(Card("", S.T("settings.localTrackers"), S.T("settings.localTrackersHint"), Switch(s.LocalTrackers, (st, on) => st with { LocalTrackers = on })));
        Add(Card("\uE71B", S.T("settings.trackersForNew"), S.T("settings.trackersForNewHint"), null,
            LinesBox(s.TrackersForNew, "udp://tracker.example:6969/announce", true, (st, lines) => st with { TrackersForNew = lines })));
        Group(S.T("settings.privacy"));
        Add(Card("\uE72E", S.T("settings.encryption"), S.T("settings.encryptionHint"),
            Choice(s.Encryption, ["preferred", "required", "off"], "settings.encryption", (st, v) => st with { Encryption = v })));
        Add(Card("\uED1A", S.T("settings.anonymous"), S.T("settings.anonymousHint"), Switch(s.Anonymous, (st, on) => st with { Anonymous = on })));
        ThoseKeptOut(s);
    }

    /// <summary>What keeping addresses out has come to, under the list's file.</summary>
    private TextBlock? keptOutWords;

    /// <summary>Addresses kept out: by a list somebody else keeps, and by hand. They hold at
    /// once, which the note at the top of the section does not say of them.</summary>
    private void ThoseKeptOut(Settings s)
    {
        Group(S.T("settings.keptOutTitle"));
        Note(S.T("settings.keptOutNote"));
        var file = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        file.Children.Add(Button(S.T("settings.choose"), async () =>
        {
            var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.Downloads };
            picker.FileTypeFilter.Add("*");
            WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
            if (await picker.PickSingleFileAsync() is { } chosen) model.Change(st => st with { IpFilter = chosen.Path });
        }));
        if (s.IpFilter != null)
        {
            var again = Button(S.T("settings.ipFilterReload"), model.ReadIpFilterAgain);
            ToolTipService.SetToolTip(again, S.T("settings.ipFilterReloadHint"));
            file.Children.Add(again);
            file.Children.Add(Button(S.T("settings.ipFilterClear"), () => model.Change(st => st with { IpFilter = null })));
        }
        var below = new StackPanel { Spacing = 4 };
        below.Children.Add(new TextBlock { Text = s.IpFilter ?? S.T("settings.ipFilterNone"), FontSize = 12.5, IsTextSelectionEnabled = s.IpFilter != null, TextWrapping = TextWrapping.Wrap });
        keptOutWords = new TextBlock { FontSize = 12.5, TextWrapping = TextWrapping.Wrap };
        below.Children.Add(keptOutWords);
        ShowKeptOut();
        Add(Card("\uE8F8", S.T("settings.ipFilter"), S.T("settings.ipFilterHint"), file, below));

        var address = new TextBox { Width = 220, PlaceholderText = "1.2.3.4, 1.2.3.0/24" };
        Button? keep = null;
        void Ban()
        {
            var said = address.Text.Split(',', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            if (said.Length == 0) return;
            address.Text = "";
            // Out of the box, so that the list is drawn again with them in it.
            keep?.Focus(FocusState.Programmatic);
            model.Ban(said);
        }
        keep = Button(S.T("settings.ban"), Ban);
        address.KeyDown += (_, e) =>
        {
            if (e.Key != Windows.System.VirtualKey.Enter) return;
            e.Handled = true;
            Ban();
        };
        var add = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        add.Children.Add(address);
        add.Children.Add(keep);
        Add(Card("\uE8F8", S.T("settings.banned"), S.T("settings.bannedHint"), add));
        if (s.Banned.Count == 0) Note(S.T("settings.bannedNone"));
        foreach (var kept in s.Banned)
        {
            var let = new Button { Content = new FontIcon { Glyph = "\uE711", FontSize = 12 }, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent), BorderThickness = new Thickness(0) };
            ToolTipService.SetToolTip(let, S.T("settings.unbanOne", ("address", kept)));
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(let, S.T("settings.unbanOne", ("address", kept)));
            let.Click += (_, _) => model.Unban([kept]);
            Add(Card("\uE8F8", kept, null, let));
        }
    }

    private void ShowKeptOut()
    {
        if (keptOutWords is not { } words) return;
        var k = model.KeptOut;
        var lines = new List<string>();
        if (k.Failed is { } why) lines.Add(S.T("settings.ipFilterFailed", ("why", why)));
        lines.Add(k.Ranges > 0 ? S.Plural("settings.keptOut", k.Ranges) : S.T("settings.keptOutNone"));
        if (k.LinesUnread > 0) lines.Add(S.Plural("settings.ipFilterUnread", k.LinesUnread));
        words.Text = string.Join("\n", lines);
        words.Foreground = Look.Brush(k.Failed != null ? Look.Alarm : Look.Mist);
    }

    private void Watch(Settings s)
    {
        Note(S.T("watch.note"));
        foreach (var w in s.Watch)
        {
            var category = new ComboBox { MinWidth = 150 };
            category.Items.Add(S.T("category.none"));
            foreach (var c in s.Categories) category.Items.Add(c.Name);
            category.SelectedIndex = w.Category is { } wc ? Math.Max(0, s.Categories.FindIndex(c => c.Name == wc) + 1) : 0;
            var folder = w.Folder;
            category.SelectionChanged += (_, _) =>
            {
                var name = category.SelectedIndex > 0 ? (string)category.SelectedItem : null;
                model.Change(st => st with { Watch = [.. st.Watch.Select(x => x.Folder == folder ? x with { Category = name } : x)] });
            };
            var remove = new Button { Content = new FontIcon { Glyph = "", FontSize = 14 } };
            ToolTipService.SetToolTip(remove, S.T("watch.remove", ("folder", folder)));
            remove.Click += (_, _) => model.Change(st => st with { Watch = [.. st.Watch.Where(x => x.Folder != folder)] });
            var end = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
            end.Children.Add(category);
            end.Children.Add(remove);
            Add(Card("", folder, null, end));
        }
        Add(Button(S.T("watch.add"), async () =>
        {
            if (await PickFolder() is { } f && s.Watch.All(w => w.Folder != f))
                model.Change(st => st with { Watch = [.. st.Watch, new WatchFolder { Folder = f }] });
        }).With(b => b.Margin = new Thickness(0, 8, 0, 0)));
    }

    private void Categories(Settings s)
    {
        foreach (var c in s.Categories)
        {
            var name = c.Name;
            var menu = new MenuFlyout();
            menu.Items.Add(Item(S.T("category.folder"), async () =>
            {
                if (await PickFolder() is { } f) model.SaveCategory(name, f);
            }));
            if (c.Folder != null) menu.Items.Add(Item(S.T("category.noFolder"), () => model.SaveCategory(name, null)));
            menu.Items.Add(Item(S.T("category.rename"), async () =>
            {
                if (await Ask(S.T("category.rename"), name) is { Length: > 0 } to && to != name) model.RenameCategory(name, to);
            }));
            menu.Items.Add(new MenuFlyoutSeparator());
            menu.Items.Add(Item(S.T("category.remove"), () => model.RemoveCategory(name)));
            var more = new Button { Content = new FontIcon { Glyph = "", FontSize = 14 }, Flyout = menu };
            Add(Card("", name, c.Folder ?? S.T("category.noFolder"), more));
        }
        Add(Button(S.T("category.add"), async () =>
        {
            if (await Ask(S.T("category.name"), "") is { Length: > 0 } n) model.SaveCategory(n, null);
        }).With(b => b.Margin = new Thickness(0, 8, 0, 0)));
    }

    private static MenuFlyoutItem Item(string text, Action act)
    {
        var item = new MenuFlyoutItem { Text = text };
        item.Click += (_, _) => act();
        return item;
    }

    /// <summary>A name typed in Windows' dialog; null when it was let be.</summary>
    private async Task<string?> Ask(string title, string start)
    {
        var box = new TextBox { Text = start, Width = 320 };
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot, Title = title, Content = box, RequestedTheme = ElementTheme.Dark,
            PrimaryButtonText = S.T("win.done"), CloseButtonText = S.T("common.cancel"), DefaultButton = ContentDialogButton.Primary,
        };
        return await MainWindow.Present(dialog) == ContentDialogResult.Primary ? box.Text.Trim() : null;
    }
}

internal static class Fluent
{
    /// <summary>A control with something done to it, in an expression.</summary>
    public static T With<T>(this T element, Action<T> change)
    {
        change(element);
        return element;
    }
}

/// <summary>What only the Windows app keeps: its language. A file beside the engine's state.</summary>
public static class AppPreferences
{
    public static string? Folder { get; set; }

    private static string? File => Folder is { } f ? System.IO.Path.Combine(f, "windows-app.json") : null;

    public static string? Language
    {
        get
        {
            try
            {
                if (File is not { } f || !System.IO.File.Exists(f)) return null;
                var text = System.IO.File.ReadAllText(f);
                var at = text.IndexOf("\"language\":\"", StringComparison.Ordinal);
                if (at < 0) return null;
                var start = at + 12;
                var end = text.IndexOf('"', start);
                return end > start ? text[start..end] : null;
            }
            catch (IOException) { return null; }
        }
        set
        {
            if (File is not { } f) return;
            try { System.IO.File.WriteAllText(f, value is { } v && v.All(char.IsAsciiLetter) ? $"{{\"language\":\"{v}\"}}" : "{}"); }
            catch (IOException) { }
        }
    }
}
