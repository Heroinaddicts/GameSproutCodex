using System;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Windows.Forms;

[assembly: AssemblyTitle("Qwen Codex DIY 桌面入口")]
[assembly: AssemblyDescription("打开独立的 Qwen Codex DIY 桌面程序")]

internal static class PreviousDesktopEntry
{
    [STAThread]
    private static int Main()
    {
        var desktop = Path.Combine(AppDomain.CurrentDomain.BaseDirectory,
            "Codex-DIY", "Qwen-Codex-DIY.exe");
        try
        {
            using (Process.Start(new ProcessStartInfo(desktop) {
                WorkingDirectory = Path.GetDirectoryName(desktop), UseShellExecute = false
            })) { }
            return 0;
        }
        catch (Exception error)
        {
            MessageBox.Show(error.Message, "无法打开 Qwen Codex DIY",
                MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }
}
