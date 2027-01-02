# Answers one of the app's file dialogs (#86, B2-04, B2-02): open, save, or choose a folder. They
# are the system's own, so the page cannot reach them. Finds the dialog of the given process with
# UI Automation, then answers it the way the dialog's own keys do: the path goes into the file name
# box, as typed, and the dialog gets IDOK (Open, Save, Select Folder) or IDCANCEL (Cancel).
# Returns once the dialog has closed. Prints what it saw, for a failing test to show.
param(
    [Parameter(Mandatory = $true)][int]$ProcessId,
    [string]$Path,
    [switch]$Cancel
)
$ErrorActionPreference = "Stop"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type -Namespace OpenDialog -Name Native -MemberDefinition @"
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr wParam, string lParam);
[DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "SendMessageW")]
public static extern IntPtr GetText(IntPtr window, uint message, IntPtr size, System.Text.StringBuilder text);
[DllImport("user32.dll", EntryPoint = "SendMessageW")]
public static extern IntPtr SendValue(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
[DllImport("user32.dll")]
public static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);
[DllImport("user32.dll")]
public static extern bool IsWindow(IntPtr window);
[DllImport("user32.dll")]
static extern bool IsWindowVisible(IntPtr window);
[DllImport("user32.dll")]
static extern IntPtr GetWindow(IntPtr window, uint relation);
[DllImport("user32.dll", CharSet = CharSet.Unicode)]
static extern int GetClassName(IntPtr window, System.Text.StringBuilder name, int size);
delegate bool WindowVisitor(IntPtr window, IntPtr parameter);
[DllImport("user32.dll")]
static extern bool EnumWindows(WindowVisitor visitor, IntPtr parameter);

// The dialog box that `dialog` itself shows, such as its question about replacing a file: the one
// it owns. Zero without one. Reads nothing of a dialog, so one that closes meanwhile is no error.
public static IntPtr PromptOf(IntPtr dialog) {
    IntPtr prompt = IntPtr.Zero;
    EnumWindows((window, parameter) => {
        System.Text.StringBuilder name = new System.Text.StringBuilder(16);
        if (GetWindow(window, 4) != dialog || !IsWindowVisible(window)) return true; // GW_OWNER
        if (GetClassName(window, name, name.Capacity) == 0 || name.ToString() != "#32770") return true;
        prompt = window;
        return false;
    }, IntPtr.Zero);
    return prompt;
}
"@

$Element = [System.Windows.Automation.AutomationElement]
$Scope = [System.Windows.Automation.TreeScope]
function Property($property, $value) {
    New-Object System.Windows.Automation.PropertyCondition($property, $value)
}

# The dialog is a #32770 window of the app's process: on the desktop, or under the app window,
# depending on how UI Automation shows owned windows. (It holds another #32770, the folder view,
# which must not be taken for it.)
$ofProcess = Property $Element::ProcessIdProperty $ProcessId
$isDialog = Property $Element::ClassNameProperty "#32770"
$dialog = $null
$deadline = (Get-Date).AddSeconds(20)
while (-not $dialog -and (Get-Date) -lt $deadline) {
    foreach ($window in $Element::RootElement.FindAll($Scope::Children, $ofProcess)) {
        if ($window.Current.ClassName -eq "#32770") {
            $dialog = $window
        } else {
            $dialog = $window.FindFirst($Scope::Children, $isDialog)
        }
        if ($dialog) { break }
    }
    if (-not $dialog) { Start-Sleep -Milliseconds 200 }
}
if (-not $dialog) { throw "the file dialog did not appear" }
$dialogWindow = [IntPtr]$dialog.Current.NativeWindowHandle

# Standard ids of the common file dialog: IDOK (1) is Open, Save or Select Folder, IDCANCEL (2)
# is Cancel, and the file name box is the Edit control 1148 (1001 in some save dialogs, 1152 when
# choosing a folder).
$WM_SETTEXT = 0x000C
$WM_GETTEXT = 0x000D
$WM_COMMAND = 0x0111
$WM_KEYDOWN = 0x0100
$WM_KEYUP = 0x0101
$WM_CHAR = 0x0102
$EM_SETSEL = 0x00B1
$VK_BACK = 0x08
$TDM_CLICK_BUTTON = 0x0466
$IDYES = 6
function Text-Of($window) {
    $text = New-Object System.Text.StringBuilder 2048
    [void][OpenDialog.Native]::GetText($window, $WM_GETTEXT, [IntPtr]2048, $text)
    $text.ToString()
}
# Puts `$text` in the box as if typed. A save dialog keeps the name it suggested unless the user
# types: set as text alone, the path is shown but the file is saved under the suggestion, in the
# dialog's folder (seen on CI). So it goes in with one character too many, which a real
# Backspace then removes.
function Type-Into($box, $text) {
    [void][OpenDialog.Native]::SendMessage($box, $WM_SETTEXT, [IntPtr]::Zero, "${text}x")
    $end = [IntPtr]($text.Length + 1)
    [void][OpenDialog.Native]::SendValue($box, $EM_SETSEL, $end, $end)
    [void][OpenDialog.Native]::SendValue($box, $WM_KEYDOWN, [IntPtr]$VK_BACK, [IntPtr]1)
    [void][OpenDialog.Native]::SendValue($box, $WM_CHAR, [IntPtr]$VK_BACK, [IntPtr]1)
    [void][OpenDialog.Native]::SendValue($box, $WM_KEYUP, [IntPtr]$VK_BACK, [IntPtr]0xC0000001)
}
# The dialog's title, its edit boxes and its address bar, as one line.
function Describe($when) {
    $edits = $dialog.FindAll($Scope::Descendants, (Property $Element::ClassNameProperty "Edit")) | ForEach-Object {
        $hidden = if ($_.Current.IsOffscreen) { " hidden" } else { "" }
        "$($_.Current.AutomationId)$hidden='$(Text-Of ([IntPtr]$_.Current.NativeWindowHandle))'"
    }
    $bars = $dialog.FindAll($Scope::Descendants, (Property $Element::ClassNameProperty "ToolbarWindow32")) |
        ForEach-Object { $_.Current.Name } | Where-Object { $_ }
    Write-Output "$when`: dialog '$($dialog.Current.Name)'; edits $($edits -join ', '); bars $($bars -join ' | ')"
}
Describe "found"
if ($Cancel) {
    $command = 2
} else {
    $isEdit = Property $Element::ClassNameProperty "Edit"
    $fileName = $null
    foreach ($id in @("1148", "1001", "1152")) {
        $candidates = $dialog.FindAll($Scope::Descendants,
            (New-Object System.Windows.Automation.AndCondition((Property $Element::AutomationIdProperty $id), $isEdit)))
        # The box the user sees: a dialog can hold hidden edits with these ids too.
        $fileName = $candidates | Where-Object { -not $_.Current.IsOffscreen } | Select-Object -First 1
        if ($fileName) { break }
    }
    if (-not $fileName) {
        $edits = ($dialog.FindAll($Scope::Descendants, $isEdit) | ForEach-Object { $_.Current.AutomationId }) -join ", "
        throw "the file dialog has no file name box (edits: $edits)"
    }
    $box = [IntPtr]$fileName.Current.NativeWindowHandle

    # A save dialog fills in its suggested name after it appears. Typed before that, the path
    # would be replaced and the file saved somewhere else: wait until the box stays the same.
    $last = $null
    $since = Get-Date
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        $text = Text-Of $box
        if ($text -cne $last) {
            $last = $text
            $since = Get-Date
        } elseif (((Get-Date) - $since).TotalMilliseconds -ge 500) {
            break
        }
        Start-Sleep -Milliseconds 100
    }
    $typed = $false
    for ($attempt = 1; $attempt -le 5 -and -not $typed; $attempt++) {
        Type-Into $box $Path
        Start-Sleep -Milliseconds 300
        $typed = (Text-Of $box) -ceq $Path
    }
    if (-not $typed) {
        # Never confirm a path other than the one asked for.
        [void][OpenDialog.Native]::PostMessage($dialogWindow, $WM_COMMAND, [IntPtr]2, [IntPtr]::Zero)
        throw "the path did not stay in the file name box (it holds '$(Text-Of $box)')"
    }
    Describe "typed into $($fileName.Current.AutomationId)"
    $command = 1
}
# The first OK with a typed path may only go into the path's folder, so OK is repeated while the
# dialog stays open. Choosing a folder, the next OK selects the folder the dialog is then in. A save
# dialog may have put its suggested name back meanwhile: the path is typed again first, or the
# file would be saved under that name.
$choosingFolder = -not $Cancel -and (Test-Path -LiteralPath $Path -PathType Container)
# Whether the file name box holds something other than the path. A dialog that closes destroys the
# box some 15 ms before its own window, and a destroyed box reads as empty: so it must still be
# there after it was read.
function Box-Lost-Path {
    (Text-Of $box) -cne $Path -and [OpenDialog.Native]::IsWindow($box)
}
$asked = ""
for ($attempt = 1; $attempt -le 3 -and [OpenDialog.Native]::IsWindow($dialogWindow); $attempt++) {
    if ($attempt -gt 1 -and -not $Cancel -and -not $choosingFolder -and (Box-Lost-Path)) {
        try {
            Describe "went to the folder"
        } catch {
            # Closing while it was described is no error; open and not readable is one.
            if ([OpenDialog.Native]::IsWindow($box)) { throw }
        }
        Type-Into $box $Path
        Start-Sleep -Milliseconds 300
        if (Box-Lost-Path) {
            [void][OpenDialog.Native]::PostMessage($dialogWindow, $WM_COMMAND, [IntPtr]2, [IntPtr]::Zero)
            throw "the path did not stay in the file name box (it holds '$(Text-Of $box)')"
        }
    }
    [void][OpenDialog.Native]::PostMessage($dialogWindow, $WM_COMMAND, [IntPtr]$command, [IntPtr]::Zero)
    $deadline = (Get-Date).AddSeconds(5)
    while ([OpenDialog.Native]::IsWindow($dialogWindow) -and (Get-Date) -lt $deadline) {
        if (-not $Cancel) {
            # The dialog asks before it replaces a file (FOS_OVERWRITEPROMPT): answer Yes. Only the
            # dialog's own question: the app may already show its next one, which is for the test.
            $prompt = [OpenDialog.Native]::PromptOf($dialogWindow)
            if ($prompt -ne [IntPtr]::Zero) {
                $title = Text-Of $prompt # Empty when it is just closing.
                if ($title) { $asked = " (it showed '$title')" }
                [void][OpenDialog.Native]::PostMessage($prompt, $TDM_CLICK_BUTTON, [IntPtr]$IDYES, [IntPtr]::Zero)
            }
        }
        Start-Sleep -Milliseconds 100
    }
}
if ([OpenDialog.Native]::IsWindow($dialogWindow)) { throw "the file dialog did not close$asked" }
