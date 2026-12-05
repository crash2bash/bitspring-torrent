using BitSpringTorrent.Core;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Windows.Storage.Pickers;

namespace BitSpringTorrent;

/// <summary>A torrent's own limits, priority, seeding and folder. What is set holds at once.</summary>
public sealed partial class OptionsDialog : ContentDialog
{
    private readonly AppModel model;
    private readonly TorrentSummary t;
    private readonly IntPtr window;
    private readonly bool ready;
    private Strings S => model.S;
    private readonly DispatcherQueueTimer settle = DispatcherQueue.GetForCurrentThread().CreateTimer();
    private Action? pending;

    public OptionsDialog(AppModel model, TorrentSummary torrent, IntPtr window)
    {
        this.model = model;
        t = torrent;
        this.window = window;
        InitializeComponent();
        Title = t.Name;
        CloseButtonText = S.T("win.done");
        CloseButtonStyle = (Style)Application.Current.Resources["AccentButtonStyle"];

        SpeedWord.Text = S.T("win.ownLimits");
        DownWord.Text = S.T("limit.down");
        UpWord.Text = S.T("limit.up");
        DownSlider.Maximum = UpSlider.Maximum = Limits.Steps.Length - 1;
        DownOn.IsOn = t.DownloadLimit != null;
        UpOn.IsOn = t.UploadLimit != null;
        DownSlider.Value = Math.Min(Limits.Steps.Length - 1, Limits.Index(t.DownloadLimit ?? 5 * 1024 * 1024));
        UpSlider.Value = Math.Min(Limits.Steps.Length - 1, Limits.Index(t.UploadLimit ?? 1024 * 1024));
        ShareLine.Text = t.DownloadShare is { } share ? S.T("limit.share", ("speed", Format.Rate(share, S))) : "";
        ShareLine.Visibility = ShareLine.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

        PriorityWord.Text = S.T("priority.title");
        LowButton.Content = S.T("priority.low");
        NormalButton.Content = S.T("priority.normal");
        HighButton.Content = S.T("priority.high");
        ShowPriority(t.Priority);

        SeedWord.Text = S.T("seed.title");
        var common = model.Settings is { } st ? Common(st) : "";
        SeedCommon.Content = common.Length > 0 ? $"{S.T("seed.common")} ({common})" : S.T("seed.common");
        SeedForever.Content = S.T("seed.forever");
        SeedOwn.Content = S.T("seed.own");
        RatioWord.Text = S.T("seed.ratio");
        MinutesWord.Text = S.T("seed.minutes");
        RatioBox.Value = t.Seeding.Ratio is { } r ? r : double.NaN;
        MinutesBox.Value = t.Seeding.Minutes is { } m ? m : double.NaN;
        (t.Seeding.Rule switch { "forever" => SeedForever, "own" => SeedOwn, _ => SeedCommon }).IsChecked = true;

        FolderWord.Text = S.T("details.folder");
        FolderText.Text = t.OutputFolder;
        ToolTipService.SetToolTip(FolderText, t.OutputFolder);
        MoveButton.Content = S.T("move.do");
        Scales();
        ready = true;
    }

    /// <summary>What the settings say for all: "ratio 2", "ratio 2 or 3 h".</summary>
    private string Common(Settings s)
    {
        var parts = new List<string>();
        if (s.SeedRatio is { } r) parts.Add($"{S.T("seed.ratio").ToLowerInvariant()} {Format.Number(r, r % 1 == 0 ? 0 : 1, S)}");
        if (s.SeedMinutes is { } m) parts.Add(Format.Eta(m * 60UL, S));
        return parts.Count == 0 ? S.T("seed.noLimit").ToLowerInvariant() : string.Join(S.T("seed.or"), parts);
    }

    private void Scales()
    {
        DownSlider.IsEnabled = DownOn.IsOn;
        UpSlider.IsEnabled = UpOn.IsOn;
        DownValue.Text = DownOn.IsOn ? Limits.Text(Limits.Value((int)DownSlider.Value), S) : S.T("limit.none");
        UpValue.Text = UpOn.IsOn ? Limits.Text(Limits.Value((int)UpSlider.Value), S) : S.T("limit.none");
    }

    /// <summary>Saved once the scales stand still a moment.</summary>
    private void SaveLimits()
    {
        Scales();
        if (!ready) return;
        pending = () => model.SetTorrentLimits(t.Id,
            DownOn.IsOn ? Limits.Value((int)DownSlider.Value) : null,
            UpOn.IsOn ? Limits.Value((int)UpSlider.Value) : null);
        settle.Interval = TimeSpan.FromMilliseconds(500);
        settle.IsRepeating = false;
        settle.Tick -= OnSettled;
        settle.Tick += OnSettled;
        settle.Stop();
        settle.Start();
    }

    private void OnSettled(DispatcherQueueTimer sender, object args)
    {
        var save = pending;
        pending = null;
        save?.Invoke();
    }

    private void OnDownOn(object sender, RoutedEventArgs e) => SaveLimits();
    private void OnUpOn(object sender, RoutedEventArgs e) => SaveLimits();
    private void OnDown(object sender, RangeBaseValueChangedEventArgs e) => SaveLimits();
    private void OnUp(object sender, RangeBaseValueChangedEventArgs e) => SaveLimits();

    private void ShowPriority(Priority p)
    {
        LowButton.IsChecked = p == Priority.Low;
        NormalButton.IsChecked = p == Priority.Normal;
        HighButton.IsChecked = p == Priority.High;
    }

    private void OnPriority(object sender, RoutedEventArgs e)
    {
        if (sender is not ToggleButton { Tag: string tag }) return;
        var p = tag switch { "low" => Priority.Low, "high" => Priority.High, _ => Priority.Normal };
        ShowPriority(p);
        model.SetPriority([t.Id], p);
    }

    private void OnSeed(object sender, RoutedEventArgs e)
    {
        RatioBox.IsEnabled = MinutesBox.IsEnabled = SeedOwn.IsChecked == true;
        if (!ready) return;
        SaveSeeding();
    }

    private void OnOwnSeed(NumberBox sender, NumberBoxValueChangedEventArgs args)
    {
        if (ready && SeedOwn.IsChecked == true) SaveSeeding();
    }

    private void SaveSeeding()
    {
        var rule = SeedOwn.IsChecked == true
            ? SeedRule.Own(double.IsNaN(RatioBox.Value) ? null : (float)RatioBox.Value, double.IsNaN(MinutesBox.Value) ? null : (uint)MinutesBox.Value)
            : SeedForever.IsChecked == true ? SeedRule.Forever : SeedRule.Common;
        model.SetSeeding([t.Id], rule);
    }

    /// <summary>Move…: a folder from Windows' picker; the dialog closes and the list shows the
    /// move going on.</summary>
    private async void OnMove(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.Downloads };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        if (await picker.PickSingleFolderAsync() is not { } folder) return;
        Hide();
        await MainWindow.MoveTo(model, t.Id, folder.Path, XamlRoot);
    }
}
