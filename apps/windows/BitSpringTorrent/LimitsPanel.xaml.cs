using BitSpringTorrent.Core;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Windows.UI;

namespace BitSpringTorrent;

/// <summary>The speed limits' flyout: shown from the session's bar and from Speed limits.</summary>
public sealed partial class LimitsPanel : UserControl
{
    private readonly AppModel model;
    private Strings S => model.S;
    private readonly Border[,] cells = new Border[7, 24];
    private bool[,]? painting;
    private bool paint;
    private bool filling;

    public LimitsPanel(AppModel model)
    {
        this.model = model;
        InitializeComponent();
        TitleWord.Text = S.T("mac.limitsTitle");
        UsualWord.Text = S.T("limit.usual");
        SecondWord.Text = S.T("limit.second");
        ClockWord.Text = S.T("mac.byClock");
        HoursHint.Text = S.T("mac.hoursHint");
        DownSlider.Maximum = Limits.Steps.Length;
        UpSlider.Maximum = Limits.Steps.Length;

        var days = Limits.Days(S);
        for (var d = 0; d < 7; d++)
        {
            Week.RowDefinitions.Add(new RowDefinition { Height = new GridLength(10) });
            DayNames.Children.Add(new TextBlock { Text = days[d], FontSize = 10, Height = 10, LineHeight = 10, LineStackingStrategy = LineStackingStrategy.BlockLineHeight, TextLineBounds = TextLineBounds.Tight, Foreground = Look.Brush(Look.MistDim), FontFamily = (Microsoft.UI.Xaml.Media.FontFamily)Application.Current.Resources["Text"] });
        }
        for (var h = 0; h < 24; h++) Week.ColumnDefinitions.Add(new ColumnDefinition());
        for (var d = 0; d < 7; d++)
            for (var h = 0; h < 24; h++)
            {
                var cell = new Border { CornerRadius = new CornerRadius(2) };
                Grid.SetRow(cell, d);
                Grid.SetColumn(cell, h);
                Week.Children.Add(cell);
                cells[d, h] = cell;
            }
        Fill();
    }

    private bool Second => model.Snapshot?.Session.AltLimits ?? model.Settings?.AltLimits ?? false;

    /// <summary>Everything as the settings and the session are now.</summary>
    public void Fill()
    {
        filling = true;
        var s = model.Settings;
        HoldsLine.Text = Limits.Holds(model.Snapshot?.Session, S);
        UsualCard.IsChecked = !Second;
        SecondCard.IsChecked = Second;
        UsualDown.Text = "↓ " + Limits.Text(s?.DownloadLimit, S);
        UsualUp.Text = "↑ " + Limits.Text(s?.UploadLimit, S);
        SecondDown.Text = "↓ " + Limits.Text(s?.AltDownloadLimit, S);
        SecondUp.Text = "↑ " + Limits.Text(s?.AltUploadLimit, S);
        var set = S.T(Second ? "limit.second" : "limit.usual").ToLowerInvariant();
        DownTitle.Text = S.T("mac.setDown", ("set", set));
        UpTitle.Text = S.T("mac.setUp", ("set", set));
        DownSlider.Value = Limits.Index(Second ? s?.AltDownloadLimit : s?.DownloadLimit);
        UpSlider.Value = Limits.Index(Second ? s?.AltUploadLimit : s?.UploadLimit);
        DownValue.Text = Limits.Text(Limits.Value((int)DownSlider.Value), S);
        UpValue.Text = Limits.Text(Limits.Value((int)UpSlider.Value), S);
        ClockSwitch.IsOn = s?.AltSchedule.On ?? false;
        Week.Opacity = ClockSwitch.IsOn ? 1 : 0.45;
        Draw(s != null ? Limits.Grid(s.AltSchedule) : new bool[7, 24]);
        filling = false;
    }

    private void Draw(bool[,] grid)
    {
        for (var d = 0; d < 7; d++)
            for (var h = 0; h < 24; h++)
                cells[d, h].Background = Look.Brush(grid[d, h] ? Color.FromArgb(0x9E, 0xE8, 0xED, 0xEA) : Color.FromArgb(0x12, 255, 255, 255));
    }

    private void Changed(Func<Settings, Settings> edit)
    {
        model.Change(edit);
        Fill();
    }

    // A set switched to: what was moved on the other one is saved first, to that one.
    private void OnUsual(object sender, RoutedEventArgs e) { Flush(); model.SetAltLimits(false); Later(); }
    private void OnSecond(object sender, RoutedEventArgs e) { Flush(); model.SetAltLimits(true); Later(); }

    /// <summary>Once the engine has switched, the cards and scales follow.</summary>
    private async void Later()
    {
        await Task.Delay(400);
        Fill();
    }

    // The scales: the value shows as it moves, and is saved once it has stood still a moment
    // (a drag is one change, not ten).
    private readonly DispatcherQueueTimer settle = DispatcherQueue.GetForCurrentThread().CreateTimer();
    // Each scale's change waits apart, with its set as it was when it moved: the other scale
    // moved meanwhile never takes its place.
    private Func<Settings, Settings>? pendingDown, pendingUp;

    private void Soon()
    {
        settle.Interval = TimeSpan.FromMilliseconds(500);
        settle.IsRepeating = false;
        settle.Tick -= OnSettled;
        settle.Tick += OnSettled;
        settle.Stop();
        settle.Start();
    }

    private void OnSettled(DispatcherQueueTimer sender, object args) => Flush();

    private void Flush()
    {
        settle.Stop();
        if (pendingDown == null && pendingUp == null) return;
        Func<Settings, Settings> down = pendingDown ?? (s => s), up = pendingUp ?? (s => s);
        pendingDown = pendingUp = null;
        Changed(s => up(down(s)));
    }

    private void OnDownMoving(object sender, RangeBaseValueChangedEventArgs e)
    {
        var v = Limits.Value((int)e.NewValue);
        DownValue.Text = Limits.Text(v, S);
        if (filling) return;
        var second = Second;
        pendingDown = s => second ? s with { AltDownloadLimit = v } : s with { DownloadLimit = v };
        Soon();
    }

    private void OnUpMoving(object sender, RangeBaseValueChangedEventArgs e)
    {
        var v = Limits.Value((int)e.NewValue);
        UpValue.Text = Limits.Text(v, S);
        if (filling) return;
        var second = Second;
        pendingUp = s => second ? s with { AltUploadLimit = v } : s with { UploadLimit = v };
        Soon();
    }

    private void OnClock(object sender, RoutedEventArgs e)
    {
        if (filling) return;
        var on = ClockSwitch.IsOn;
        Changed(s => s with { AltSchedule = s.AltSchedule with { On = on } });
    }

    // The week: a press switches an hour, a drag paints the hours it passes with what the first
    // one became; let go, the week is saved.
    private (int Day, int Hour)? At(PointerRoutedEventArgs e)
    {
        var p = e.GetCurrentPoint(Week).Position;
        int h = (int)(p.X / (Week.ActualWidth / 24)), d = (int)(p.Y / 13);
        return h is >= 0 and < 24 && d is >= 0 and < 7 ? (d, h) : null;
    }

    private void OnWeekPressed(object sender, PointerRoutedEventArgs e)
    {
        if (model.Settings is not { } s || At(e) is not { } at) return;
        painting = Limits.Grid(s.AltSchedule);
        paint = !painting[at.Day, at.Hour];
        painting[at.Day, at.Hour] = paint;
        Week.CapturePointer(e.Pointer);
        Draw(painting);
    }

    private void OnWeekMoved(object sender, PointerRoutedEventArgs e)
    {
        if (painting == null || At(e) is not { } at) return;
        painting[at.Day, at.Hour] = paint;
        Draw(painting);
    }

    private void OnWeekReleased(object sender, PointerRoutedEventArgs e)
    {
        if (painting is not { } grid) return;
        painting = null;
        Week.ReleasePointerCaptures();
        var on = ClockSwitch.IsOn;
        Changed(s => s with { AltSchedule = Limits.Schedule(grid, on) });
    }
}
