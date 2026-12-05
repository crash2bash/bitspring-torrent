using System.ComponentModel;
using BitSpringTorrent.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;

namespace BitSpringTorrent;

/// <summary>Making a torrent: Windows' own dialog around the Core's CreateFlow.</summary>
public sealed partial class CreateDialog : ContentDialog
{
    public CreateFlow Flow { get; }
    private readonly IntPtr window;
    private readonly Strings S;

    public CreateDialog(CreateFlow flow, Strings strings, IntPtr window)
    {
        Flow = flow;
        S = strings;
        this.window = window;
        InitializeComponent();
        Title = S.T("create.title");
        OfWord.Text = S.T("create.of");
        PathBox.PlaceholderText = S.T("create.pathHint");
        FileButton.Content = S.T("create.file");
        FolderButton.Content = S.T("create.folder");
        TrackersBox.Header = S.T("create.trackers");
        ToolTipService.SetToolTip(TrackersBox, S.T("create.trackersHint"));
        More.Header = S.T("win.more");
        SeedsBox.Header = S.T("create.webSeeds");
        CommentBox.Header = S.T("create.comment");
        SourceBox.Header = S.T("create.source");
        SourceBox.PlaceholderText = S.T("create.sourceHint");
        PrivateWord.Text = S.T("create.private");
        PrivateNote.Text = S.T("create.privateHint");
        SeedWord.Text = S.T("create.seed");
        SeedNote.Text = S.T("create.seedHint");
        PieceBox.Header = S.T("create.piece");
        PieceBox.Items.Add(new ComboBoxItem { Content = S.T("create.pieceAuto"), Tag = 0u });
        foreach (var l in CreateFlow.Lengths) PieceBox.Items.Add(new ComboBoxItem { Content = Format.Round(l, S), Tag = l });
        PieceBox.SelectedIndex = 0;
        PrimaryButtonText = S.T("win.makeIt");
        SecondaryButtonText = S.T("create.doSave");
        CloseButtonText = S.T("common.cancel");
        PrimaryButtonStyle = (Style)Application.Current.Resources["AccentButtonStyle"];
        Flow.PropertyChanged += OnFlow;
        Buttons();
    }

    private void OnFlow(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(CreateFlow.CanMake) or nameof(CreateFlow.Seed) or nameof(CreateFlow.Making)) Buttons();
    }

    /// <summary>Into the list needs seeding on; a file needs only something to make it of.</summary>
    private void Buttons()
    {
        IsPrimaryButtonEnabled = Flow.CanMake && Flow.Seed;
        IsSecondaryButtonEnabled = Flow.CanMake;
    }

    private async void OnMake(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        var deferral = args.GetDeferral();
        try { args.Cancel = await Flow.Make(null) == null; }
        finally { deferral.Complete(); }
    }

    private async void OnMakeAndSave(ContentDialog sender, ContentDialogButtonClickEventArgs args)
    {
        var deferral = args.GetDeferral();
        try
        {
            var picker = new FileSavePicker { SuggestedStartLocation = PickerLocationId.Downloads, SuggestedFileName = Flow.Measured?.Name ?? "torrent" };
            picker.FileTypeChoices.Add(S.T("add.torrentFiles"), [".torrent"]);
            WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
            if (await picker.PickSaveFileAsync() is not { } file)
            {
                args.Cancel = true;
                return;
            }
            args.Cancel = await Flow.Make(file.Path) == null;
        }
        finally { deferral.Complete(); }
    }

    private void OnClose(ContentDialog sender, ContentDialogButtonClickEventArgs args) => Flow.Cancel();

    private async void OnFile(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker { SuggestedStartLocation = PickerLocationId.ComputerFolder };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        if (await picker.PickSingleFileAsync() is { } file) await Measure(file.Path);
    }

    private async void OnFolder(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker { SuggestedStartLocation = PickerLocationId.ComputerFolder };
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(picker, window);
        if (await picker.PickSingleFolderAsync() is { } folder) await Measure(folder.Path);
    }

    public async Task Measure(string path)
    {
        PathBox.Text = path;
        await Flow.Measure(path);
    }

    private async void OnPathTyped(object sender, RoutedEventArgs e)
    {
        if (PathBox.Text.Trim() != Flow.Path) await Flow.Measure(PathBox.Text);
    }

    private async void OnPathKey(object sender, Microsoft.UI.Xaml.Input.KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Enter)
        {
            e.Handled = true;
            await Flow.Measure(PathBox.Text);
        }
    }

    private void OnTrackers(object sender, TextChangedEventArgs e) => Flow.Trackers = TrackersBox.Text;
    private void OnSeeds(object sender, TextChangedEventArgs e) => Flow.WebSeeds = SeedsBox.Text;
    private void OnComment(object sender, TextChangedEventArgs e) => Flow.Comment = CommentBox.Text;
    private void OnSource(object sender, TextChangedEventArgs e) => Flow.Source = SourceBox.Text;

    private void OnPiece(object sender, SelectionChangedEventArgs e)
    {
        if (PieceBox.SelectedItem is ComboBoxItem { Tag: uint l }) Flow.PieceLength = l == 0 ? null : l;
    }
}
