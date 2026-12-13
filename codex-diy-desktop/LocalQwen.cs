using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Net.NetworkInformation;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

namespace CodexDiyDesktop
{
    internal static class LocalQwen
    {
        private static readonly HttpClient Client = new HttpClient(new HttpClientHandler {
            UseProxy = false, AllowAutoRedirect = false
        }) {
            BaseAddress = new Uri("http://127.0.0.1:8080/"),
            Timeout = TimeSpan.FromSeconds(3)
        };
        private static readonly SemaphoreSlim Gate = new SemaphoreSlim(1, 1);

        private static async Task<bool> IsReadyAsync()
        {
            try
            {
                var json = new JavaScriptSerializer();
                var health = json.Deserialize<Dictionary<string, object>>(
                    await Client.GetStringAsync("health").ConfigureAwait(false));
                object value;
                if (health == null || !health.TryGetValue("status", out value) || !Equals(value, "ok"))
                    return false;
                var models = json.Deserialize<Dictionary<string, object>>(
                    await Client.GetStringAsync("v1/models").ConfigureAwait(false));
                if (models == null || !models.TryGetValue("data", out value) || !(value is object[]))
                    return false;
                return ((object[])value).OfType<Dictionary<string, object>>().Any(model => {
                    object id;
                    return model.TryGetValue("id", out id) && Equals(id, "qwen3.8-flash-next");
                });
            }
            catch (HttpRequestException) { return false; }
            catch (TaskCanceledException) { return false; }
            catch (ArgumentException) { return false; }
            catch (InvalidOperationException) { return false; }
        }

        public static async Task EnsureReadyAsync()
        {
            await Gate.WaitAsync().ConfigureAwait(false);
            try
            {
                if (await IsReadyAsync().ConfigureAwait(false)) return;
                if (IPGlobalProperties.GetIPGlobalProperties().GetActiveTcpListeners().Any(ep => ep.Port == 8080))
                    throw new InvalidOperationException("8080 端口已占用，本地接口尚未列出 qwen3.8-flash-next。");

                var parent = Directory.GetParent(AppDomain.CurrentDomain.BaseDirectory.TrimEnd(Path.DirectorySeparatorChar));
                var script = Path.Combine(parent.FullName, "start-qwen.cmd");
                if (!File.Exists(script)) throw new FileNotFoundException("找不到 Qwen 启动脚本。", script);
                var info = new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "cmd.exe"),
                    "/d /c start-qwen.cmd") {
                    WorkingDirectory = parent.FullName, UseShellExecute = false, CreateNoWindow = true
                };
                using (var service = Process.Start(info))
                {
                    var timer = Stopwatch.StartNew();
                    while (timer.Elapsed < TimeSpan.FromSeconds(45))
                    {
                        if (await IsReadyAsync().ConfigureAwait(false)) return;
                        if (service.HasExited)
                            throw new InvalidOperationException("Qwen 服务启动失败，退出码 " + service.ExitCode + "。");
                        await Task.Delay(400).ConfigureAwait(false);
                    }
                }
                throw new TimeoutException("等待本地 Qwen 服务就绪超时。");
            }
            finally { Gate.Release(); }
        }
    }
}
