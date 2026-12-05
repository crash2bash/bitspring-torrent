using System.ComponentModel;
using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Windows.Storage.Pickers;

namespace BitSpringTorrent;

/// <summary>Adding a torrent: Windows' own dialog around the Core's AddFlow.</summary>
public sealed partial class AddDialog : ContentDialog
{
    public AddFlow Flow { get; }
    private readonly AppModel model;
    private readonly IntPtr window;

    public AddDialog(AddFlow flow, AppModel model, IntPtr window)
    {
        Flow = flow;
        this.model = model;
        this.window = window;
        InitializeComponent();
        var s = model.S;
        LinkBox.Header = s.T("add.linkLabel");
        FileButton.Content = s.T("add.chooseFile");
        LookingWord.Text = s.T("add.looking");
        RetryButton.Content = s.T("common.back");
        SaveToWord.Text = s.T("add.saveTo");
        CategoryWord.Text = s.T("category.of");
        FilesWord.Text = s.T("details.files");
        OverExistingBox.Content = s.T("add.overExisting");
        InOrderWord.Text = s.T("mac.orderOn");
        InOrderNote.Text = s.T("mac.inOrderNote");
        StartWord.Text = s.T("add.startNow");
        StartNote.Text = s.T("mac.startNote");
        ToolTipService.SetToolTip(FolderButton, s.T("mac.chooseFolder"));
        CloseButtonText = s.T("common.cancel");
        PrimaryButtonStyle = (Style)Application.Current.Resources["AccentButtonStyle"];
        SecondaryButtonStyle = (Style)Application.Current.Resources["BrassButton"];

        CategoryBox.Items.Add(new ComboBoxItem { Content = s.T("category.none"), Tag = "" });
        foreach (var c in model.Categories) CategoryBox.Items.Add(new ComboBoxItem { Content = c, Tag = c });
        CategoryBox.SelectedIndex = Flow.Category is { } chosen ? Math.Max(0, model.Categories.IndexOf(chosen) + 1) : 0;

        Flow.PropertyChanged += OnFlow;
        Buttons();
        Opened += (_, _) => { if (Flow.Typing) LinkBox.Focus(FocusState.Programmatic); };
    }

    private void OnFlow(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(AddFlow.Stage) or nameof(AddFlow.CanWatch)) Buttons();
    }

    /// <summary>Continue while a link is typed; Add (and Add and watch, for a film) once the
    /// torrent is known.</summary>
    private void Buttons()
    {
        var s = model.S;
        PrimaryButtonText = Flow.Typing || Flow.Failed ? s.T("add.continue") : s.T("mac.add");
        SecondaryButtonText = Flow.Ready && Flow.CanWatch ? s.T("mac.addAndWatch") : "";
    }

    public static bool PrimaryOn(bool canContinue, bool canAdd) => canContinue || canAdd;

    public static Thickness Indent(double indent) => new(indent, 0, 0, 0);

    public static string Kind(bool folder, bool video) => folder ? "" : video ? "" : "";

    public static Brush ShortBrush(bool tooLittle) => Look.Brush(tooLittle ? Look.Alarm : Look.Mist);

    // --- The commands ----------------------------------------------------------------------

    private async void OnPrimary(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        var deferral = args.GetDeferral();
        try
        {
            if (Flow.Typing)
            {
                args.Cancel = true;
                await Flow.LookAtLink();
            }
            else if (!await Flow.Commit())
            {
                args.Cancel = true;
            }
        }
        finally { deferral.Complete(); }
    }

    private async void OnSecondary(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        var deferral = args.GetDeferral();
        try
        {
            if (!await Flow.Commit(watch: true)) args.Cancel = true;
        }
        finally { deferral.Complete(); }
    }

    private void OnClose(ContentDialog sender, ContentDialogButtonClickEventArgs args) => Flow.Cancel();

    private async void OnLinkKey(object sender, Microsoft.UI.Xaml.Input.KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter && Flow.CanContinue)
        {
            e.Handled = true;
            await Flow.LookAtLink();
        }
    }

    private async void OnChooseFile(object sender, RoutedEventArgs e)
    {
        if (await PickTorrent(window, model.S) is { } path) await Flow.LookAtFile(path);
    }

    private void OnRetry(object sender, RoutedEventArgs e) => Flow.Retry();

    private async void OnChooseFolder(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.Downloads };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        if (await picker.PickSingleFolderAsync() is { } folder) Flow.Folder = folder.Path;
    }

    private void OnCategory(object sender, SelectionChangedEventArgs e)
    {
        if (CategoryBox.SelectedItem is ComboBoxItem { Tag: string c }) Flow.Category = c.Length == 0 ? null : c;
    }

    private void OnChoose(object sender, RoutedEventArgs e)
    {
        if (sender is not CheckBox { Tag: FileNode node } box) return;
        // What was all in goes out; what was out, or partly in, comes all in.
        Flow.Choose(node, node.Chosen != true);
        box.IsChecked = node.Chosen;
    }

    private void OnOpen(object sender, RoutedEventArgs e)
    {
        if (sender is Button { Tag: FileNode node }) Flow.Toggle(node);
    }

    private void OnPriority(object sender, RoutedEventArgs e)
    {
        if (sender is not Button { Tag: FileNode node } at) return;
        var s = model.S;
        var menu = new MenuFlyout();
        foreach (var p in new[] { Priority.High, Priority.Normal, Priority.Low })
        {
            var item = new RadioMenuFlyoutItem { Text = s.T("priority." + p.ToString().ToLowerInvariant()), GroupName = "p", IsChecked = node.Chosen != false && node.Priority == p };
            item.Click += (_, _) => Flow.SetPriority(node, p);
            menu.Items.Add(item);
        }
        var skip = new RadioMenuFlyoutItem { Text = s.T("mac.skip"), GroupName = "p", IsChecked = node.Chosen == false };
        skip.Click += (_, _) => Flow.Choose(node, false);
        menu.Items.Add(skip);
        menu.ShowAt(at);
    }

    /// <summary>A .torrent file, chosen in Windows' own picker.</summary>
    public static async Task<string?> PickTorrent(IntPtr window, Strings s)
    {
        var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.Downloads };
        picker.FileTypeFilter.Add(".torrent");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        return (await picker.PickSingleFileAsync())?.Path;
    }
}
