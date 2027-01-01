# Shows a save dialog for file-dialog.spec.ts (#997), so that file-dialog.ps1 can be tested on what
# the app only does now and then. Never saves: the dialog is cancelled once its answer is known,
# which also keeps the path out of the computer's list of recent files. Prints one line of JSON.
#   Accept  closes the dialog after it was answered (and an existing file confirmed).
#   Next    shows another message box of this process while the answered dialog is still open.
#   Stuck   never lets the dialog close.
param(
    [Parameter(Mandatory = $true)][ValidateSet("Accept", "Next", "Stuck")][string]$Mode,
    [Parameter(Mandatory = $true)][string]$Folder
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition @"
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

public static class DialogHost {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr FindWindow(string className, string title);
    [DllImport("user32.dll")]
    static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);

    public static string Chosen = "";
    public static volatile bool BoxAnswered = false;

    static void Pump(int milliseconds) {
        Stopwatch clock = Stopwatch.StartNew();
        while (clock.ElapsedMilliseconds < milliseconds) {
            Application.DoEvents();
            Thread.Sleep(10);
        }
    }

    public static void Show(string mode, string folder) {
        Application.EnableVisualStyles();
        SaveFileDialog dialog = new SaveFileDialog();
        // A title of its own, to find its window by, whichever window is active.
        string title = "file-dialog-host " + Process.GetCurrentProcess().Id;
        dialog.Title = title;
        dialog.InitialDirectory = folder;
        dialog.FileName = "suggested.txt";
        dialog.OverwritePrompt = true;
        dialog.FileOk += (sender, e) => {
            e.Cancel = true;
            if (mode == "Stuck") return;
            Chosen = dialog.FileName;
            IntPtr window = FindWindow("#32770", title);
            if (mode == "Next") {
                Thread box = new Thread(() => {
                    MessageBox.Show("The next question of the app", "Next", MessageBoxButtons.YesNo);
                    BoxAnswered = true;
                });
                box.SetApartmentState(ApartmentState.STA);
                box.IsBackground = true;
                box.Start();
                Pump(4000); // Several looks of the helper, but less than its next OK (5 s).
            }
            PostMessage(window, 0x0111, (IntPtr)2, IntPtr.Zero); // WM_COMMAND, IDCANCEL
        };
        dialog.ShowDialog();
        if (mode == "Next") Thread.Sleep(1000);
    }
}
"@
[DialogHost]::Show($Mode, $Folder)
@{ chosen = [DialogHost]::Chosen; boxAnswered = [DialogHost]::BoxAnswered } | ConvertTo-Json -Compress
[Environment]::Exit(0)
