using System;
using System.Diagnostics;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows;

[assembly: AssemblyTitle("Qwen Codex DIY")]
[assembly: AssemblyProduct("Qwen Codex DIY")]
[assembly: AssemblyDescription("本地 Qwen 的独立 Codex 桌面客户端")]
[assembly: AssemblyVersion("1.0.0.0")]

namespace CodexDiyDesktop
{
    internal static class Program
    {
        [DllImport("user32.dll")]
        private static extern bool SetForegroundWindow(IntPtr window);

        [DllImport("user32.dll")]
        private static extern bool IsIconic(IntPtr window);

        [DllImport("user32.dll")]
        private static extern bool ShowWindowAsync(IntPtr window, int command);

        private static void ActivateExistingWindow()
        {
            using (var current = Process.GetCurrentProcess())
            {
                foreach (var other in Process.GetProcessesByName(current.ProcessName))
                using (other)
                {
                    if (other.Id == current.Id || other.SessionId != current.SessionId) continue;
                    var window = other.MainWindowHandle;
                    if (window == IntPtr.Zero) continue;
                    if (IsIconic(window)) ShowWindowAsync(window, 9);
                    SetForegroundWindow(window);
                    return;
                }
            }
        }

        [STAThread]
        private static void Main()
        {
            try
            {
                bool first;
                using (var instance = new Mutex(true, @"Local\QwenCodexDiyDesktop", out first))
                {
                    if (!first) { ActivateExistingWindow(); return; }
                    var app = new Application { ShutdownMode = ShutdownMode.OnMainWindowClose };
                    app.Run(new MainWindow());
                }
            }
            catch (Exception error)
            {
                MessageBox.Show(error.GetBaseException().Message, "Qwen Codex DIY 启动失败",
                    MessageBoxButton.OK, MessageBoxImage.Error);
            }
        }
    }
}
