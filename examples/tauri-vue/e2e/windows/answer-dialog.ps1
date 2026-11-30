# The user in the Windows test (the equivalent of answer-dialog on Linux), with Win32 via
# P/Invoke (UI Automation does not see the TaskDialog buttons). Waits for the window "An agent
# asks for your permission" and:
#   yes | no  waits `after` seconds (yes, at least 1.5: the time the accept button takes to
#             become enabled) and presses that button with TDM_CLICK_BUTTON (IDYES = 6, IDNO = 7).
#   enter | space | tab | late
#             a stray key meant for another window, one per dialog: brings it to the front and,
#             right after seeing it, presses Enter, space, or Tab and space; late, Enter at 1.5 s.
#             The key must close it; otherwise it closes it with "No" to clean up and exits with an error.
#   none      exits with 0 if no dialog is open.
#   gone      presses nothing: waits for the dialog and exits with 0 if it closes on its own within 10 s.
# Exits with 0 if the dialog was open when pressing and then closed.
# Usage: answer-dialog.ps1 yes|no|enter|space|tab|late|none|gone [after_s]
param([ValidateSet('yes', 'no', 'enter', 'space', 'tab', 'late', 'none', 'gone')][string]$Answer, [int]$After = 0)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
# Twice in the same session (live.ps1 chains `gone` and `no`), the type already exists.
if (-not ('W' -as [type])) { Add-Type @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class W {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
  [StructLayout(LayoutKind.Sequential)] struct GuiInfo { public int cbSize, flags; public IntPtr active, focus, capture, menuOwner, moveSize, caret; public int l, t, r, b; }
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
  [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint tid, ref GuiInfo g);
  public static IntPtr Find(string title) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => {
      var s = new StringBuilder(256);
      GetWindowText(h, s, 256);
      if (IsWindowVisible(h) && s.ToString() == title) { found = h; return false; }
      return true;
    }, IntPtr.Zero);
    return found;
  }
  public static void Tap(byte vk) { keybd_event(vk, 0, 0, UIntPtr.Zero); keybd_event(vk, 0, 2, UIntPtr.Zero); }
  // A "real" key (Alt) unlocks SetForegroundWindow, but only if needed: with the dialog in
  // front, Alt would put it in menu mode and Enter or space would open the system menu.
  public static bool Front(IntPtr h) {
    if (GetForegroundWindow() != h) { Tap(0x12); SetForegroundWindow(h); }
    return GetForegroundWindow() == h;
  }
  // For the log: whether it is in front, what has the focus and whether it is in menu mode (flags & 4).
  public static string State(IntPtr h) {
    var g = new GuiInfo(); g.cbSize = Marshal.SizeOf(g);
    GetGUIThreadInfo(GetWindowThreadProcessId(h, IntPtr.Zero), ref g);
    return "front=" + (GetForegroundWindow() == h) + " focus=0x" + g.focus.ToString("x") + " flags=0x" + g.flags.ToString("x");
  }
  public static void Click(IntPtr h, int id) { PostMessage(h, 0x0400 + 102, (IntPtr)id, IntPtr.Zero); } // TDM_CLICK_BUTTON
}
'@ }
$Title = 'An agent asks for your permission'
function Open($h) { [W]::Find($Title) -eq $h }

if ($Answer -eq 'none') {
  if ([W]::Find($Title) -ne [IntPtr]::Zero) { Write-Output 'a dialog is open'; exit 1 }
  Write-Output 'no dialog open'; exit 0
}

$start = [Diagnostics.Stopwatch]::StartNew()
while (($h = [W]::Find($Title)) -eq [IntPtr]::Zero) {
  if ($start.Elapsed.TotalSeconds -gt 60) { Write-Output 'the dialog did not appear within 60 s'; exit 1 }
  Start-Sleep -Milliseconds 100
}
$seen = $start.ElapsedMilliseconds
Write-Output "dialog seen after $seen ms"

if ($Answer -eq 'gone') {
  # This window, not another one with the same title.
  while ([W]::IsWindowVisible($h)) {
    if ($start.ElapsedMilliseconds - $seen -gt 10000) { Write-Output 'the dialog is still open after 10 s without anyone touching it'; exit 1 }
    Start-Sleep -Milliseconds 50
  }
  Write-Output "dialog closed on its own $($start.ElapsedMilliseconds - $seen) ms after seeing it"; exit 0
}

$keys = @{ enter = 0, @(0x0D); space = 0, @(0x20); tab = 0, @(0x09, 0x20); late = 1500, @(0x0D) }[$Answer]
if ($keys) {
  Start-Sleep -Milliseconds ([Math]::Max(0, $seen + $keys[0] - $start.ElapsedMilliseconds))
  if (-not (Open $h)) { Write-Output 'the dialog was already gone when about to press'; exit 1 }
  Write-Output "before: $([W]::State($h))"
  if (-not [W]::Front($h)) { Write-Output 'could not bring the dialog to the front'; [W]::Click($h, 7); exit 1 }
  Write-Output "on press: $([W]::State($h))"
  foreach ($vk in $keys[1]) { [W]::Tap($vk) }
  Write-Output "keys $($keys[1] -join ',') $($start.ElapsedMilliseconds - $seen) ms after seeing it"
} else {
  Start-Sleep -Milliseconds ([Math]::Max($After * 1000, $(if ($Answer -eq 'yes') { 1500 } else { 0 })))
  if (-not (Open $h)) { Write-Output 'the dialog was already gone'; exit 1 }
  [W]::Click($h, @{ yes = 6; no = 7 }[$Answer])
}

$pressed = [Diagnostics.Stopwatch]::StartNew()
while (Open $h) {
  if ($pressed.Elapsed.TotalSeconds -gt 5) {
    Write-Output "pressed but the dialog is still open: $([W]::State($h))"
    if ($keys) { [W]::Click($h, 7) }
    exit 1
  }
  Start-Sleep -Milliseconds 50
}
Write-Output "answered `"$Answer`" after $($start.ElapsedMilliseconds) ms"
exit 0
