// Independent updater for the existing schema-1 transaction; no bundled Python.
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

using Json = System.Collections.Generic.Dictionary<string, object>;

internal static class WindyUpdater
{
    private const string Manifest = "package-files.json";
    private const string Program = "WindyTranslator.exe";
    private const string Helper = "WindyUpdater.exe";
    private const int SmallJson = 16384;
    private const int MaxManifest = 8 * 1024 * 1024;
    private static readonly UTF8Encoding Utf8 = new UTF8Encoding(false, true);
    private static readonly JavaScriptSerializer Serializer =
        new JavaScriptSerializer { MaxJsonLength = MaxManifest };
    private static readonly Regex DigestPattern = new Regex(@"\A[0-9a-f]{64}\z");
    private static readonly Regex Reserved = new Regex(
        @"\A(CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|\z)", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    private static extern bool MoveFileEx(string source, string destination, int flags);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr OpenProcess(uint access, bool inherit, int processId);

    [DllImport("kernel32.dll")]
    private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);

    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);

    private static void Require(bool condition, string message)
    {
        if (!condition) throw new InvalidDataException(message);
    }

    private static bool Exists(string path)
    {
        try { File.GetAttributes(path); return true; }
        catch (FileNotFoundException) { return false; }
        catch (DirectoryNotFoundException) { return false; }
    }

    private static void RejectLink(string path)
    {
        if (Exists(path))
            Require((File.GetAttributes(path) & FileAttributes.ReparsePoint) == 0,
                "更新目录包含链接，请移至普通文件夹后重试。");
    }

    private static string Contained(string root, string name)
    {
        RejectLink(root);
        string path = root;
        foreach (string part in name.Split('/'))
        {
            Require(part.Length > 0 && part != "." && part != ".." &&
                !part.EndsWith(".") && !part.EndsWith(" ") &&
                part.IndexOfAny(Path.GetInvalidFileNameChars()) < 0 && !Reserved.IsMatch(part),
                "安装包包含不安全的路径。");
            path = Path.Combine(path, part);
            RejectLink(path);
        }
        return path;
    }

    private static string Managed(string root, string name)
    {
        Require(name == Program || name == Helper || name == Manifest ||
            name.StartsWith("_internal/", StringComparison.Ordinal) ||
            name.StartsWith("tools/", StringComparison.Ordinal), "安装包包含程序范围之外的文件。");
        return Contained(root, name);
    }

    private static Json ReadJson(string root, string name, int limit)
    {
        using (var stream = File.OpenRead(Contained(root, name)))
        {
            Require(stream.Length <= limit, "更新信息过大，请重新下载安装包。");
            using (var reader = new StreamReader(stream, Utf8))
                return Serializer.Deserialize<Json>(reader.ReadToEnd());
        }
    }

    private static void Move(string source, string target, bool retryStateWrite = false)
    {
        int error;
        for (int attempt = 0; ; ++attempt)
        {
            if (MoveFileEx(source, target, 0x1 | 0x8)) return; // REPLACE_EXISTING | WRITE_THROUGH
            error = Marshal.GetLastWin32Error();
            // The app can briefly read transaction state without DELETE sharing.
            if (!retryStateWrite || attempt >= 20 || (error != 5 && error != 32 && error != 33))
                throw new IOException(target, new Win32Exception(error));
            Thread.Sleep(50);
        }
    }

    private static void WriteJson(string root, string name, Json value)
    {
        var tmp = Contained(root, name + "." + Guid.NewGuid().ToString("N") + ".tmp");
        try
        {
            using (var file = new FileStream(tmp, FileMode.CreateNew, FileAccess.Write))
            {
                var bytes = Utf8.GetBytes(Serializer.Serialize(value));
                file.Write(bytes, 0, bytes.Length);
                file.Flush(true);
            }
            Move(tmp, Contained(root, name), retryStateWrite: true);
        }
        finally { if (File.Exists(tmp)) File.Delete(tmp); }
    }

    private static string Hex(byte[] bytes)
    {
        return BitConverter.ToString(bytes).Replace("-", "").ToLowerInvariant();
    }

    private static bool Matches(string path, string expected, long size = -1)
    {
        if (!File.Exists(path) || (size >= 0 && new FileInfo(path).Length != size))
            return false;
        using (var sha = SHA256.Create())
        using (var file = File.OpenRead(path))
            return String.Equals(Hex(sha.ComputeHash(file)), expected, StringComparison.Ordinal);
    }

    private static void Verify(string path, string expected, long size = -1)
    {
        Require(Matches(path, expected, size), "文件已修改或不完整：" + Path.GetFileName(path));
    }

    private sealed class Entry
    {
        internal readonly long Size;
        internal readonly string Hash;
        internal Entry(Json item)
        {
            object size = item["size"];
            Require(size is int || size is long, "安装包文件长度无效。");
            Size = Convert.ToInt64(size);
            Hash = (string)item["sha256"];
            Require(Size >= 0 && Size <= 2147483648L && DigestPattern.IsMatch(Hash), "安装包文件校验信息无效。");
        }
    }

    private static Dictionary<string, Entry> LoadManifest(string root)
    {
        var data = ReadJson(root, Manifest, MaxManifest);
        var files = (Json)data["files"];
        Require(Equals(data["schemaVersion"], 1) && files.Count > 0 && files.Count <= 40000,
            "安装包文件清单无效。");
        var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var result = new Dictionary<string, Entry>(StringComparer.Ordinal);
        foreach (var item in files)
        {
            Managed(root, item.Key);
            Require(item.Key != Manifest && names.Add(item.Key), "安装包文件清单无效。");
            result.Add(item.Key, new Entry((Json)item.Value));
        }
        foreach (var name in names)
        {
            for (int cut = name.LastIndexOf('/'); cut >= 0; cut = name.LastIndexOf('/', cut - 1))
                Require(!names.Contains(name.Substring(0, cut)), "安装包文件与目录冲突。");
        }
        Require(result.Values.Sum(x => x.Size) <= 2147483648L && result.ContainsKey(Program) &&
            result.ContainsKey("_internal/build-info.json") &&
            (result.ContainsKey("_internal/" + Helper) || result.ContainsKey(Helper)), "安装包文件不完整或过大。");
        var build = ReadJson(root, "_internal/build-info.json", SmallJson);
        Require(Equals(build["autoUpdateProtocol"], 1) &&
            Equals(build["applicationBuildId"], data["applicationBuildId"]), "此安装包不支持自动更新。");
        return result;
    }

    private static bool Alive(int pid)
    {
        if (pid <= 0) return false;
        IntPtr handle = OpenProcess(0x00100000, false, pid); // SYNCHRONIZE
        if (handle == IntPtr.Zero) return Marshal.GetLastWin32Error() != 87;
        try { return WaitForSingleObject(handle, 0) != 0; }
        finally { CloseHandle(handle); }
    }

    private sealed class InstallLock : IDisposable
    {
        private readonly Mutex mutex;
        internal InstallLock(string key)
        {
            mutex = new Mutex(false, @"Local\WindyInstall-" + key);
            bool acquired;
            try { acquired = mutex.WaitOne(0); }
            catch (AbandonedMutexException) { acquired = true; }
            if (!acquired)
            {
                mutex.Dispose();
                throw new IOException("该目录中的 WindyTranslator 仍在运行，请先关闭原窗口。");
            }
        }
        public void Dispose() { mutex.ReleaseMutex(); mutex.Dispose(); }
    }

    private static void ReplaceFiles(string work, string install, Json task)
    {
        var staged = Contained(work, "staged");
        Verify(Contained(install, Manifest), (string)task["oldManifestHash"]);
        Verify(Contained(staged, Manifest), (string)task["newManifestHash"]);
        var old = LoadManifest(install);
        var next = LoadManifest(staged);
        var names = old.Keys.Union(next.Keys, StringComparer.Ordinal).Where(n =>
            !old.ContainsKey(n) || !next.ContainsKey(n) || old[n].Hash != next[n].Hash ||
            old[n].Size != next[n].Size).OrderBy(n => n, StringComparer.Ordinal).Concat(new[] { Manifest }).ToArray();
        var originals = new Json();
        var backup = Contained(work, "backup");
        foreach (var name in names)
        {
            var target = Managed(install, name);
            bool existed = name == Manifest || old.ContainsKey(name);
            originals[name] = existed;
            if (existed)
            {
                var hash = name == Manifest ? (string)task["oldManifestHash"] : old[name].Hash;
                Verify(target, hash);
                Verify(Managed(backup, name), hash);
            }
            else Require(!Exists(target), "更新会覆盖额外文件：" + name);
            if (name == Manifest) Verify(Managed(staged, name), (string)task["newManifestHash"]);
            else if (next.ContainsKey(name)) Verify(Managed(staged, name), next[name].Hash, next[name].Size);
        }
        WriteJson(work, "journal.json", new Json { { "originals", originals } });
        foreach (var name in names)
        {
            var target = Managed(install, name);
            if (name == Manifest || next.ContainsKey(name))
            {
                Directory.CreateDirectory(Path.GetDirectoryName(target));
                Move(Managed(staged, name), target);
                Verify(target, name == Manifest ? (string)task["newManifestHash"] : next[name].Hash);
            }
            else File.Delete(target);
        }
    }

    private static void Restore(string work, string install, Json task)
    {
        if (!File.Exists(Contained(work, "journal.json"))) return;
        var originals = (Json)ReadJson(work, "journal.json", MaxManifest)["originals"];
        var backup = Contained(work, "backup");
        Verify(Contained(backup, Manifest), (string)task["oldManifestHash"]);
        // The backup contains only changed files. Validate its manifest identity
        // against the task, then use the original entries to authenticate each copy.
        var old = (Json)ReadJson(backup, Manifest, MaxManifest)["files"];
        foreach (var item in originals)
        {
            var target = Managed(install, item.Key);
            bool existed = item.Key == Manifest || old.ContainsKey(item.Key);
            Require((bool)item.Value == existed, "恢复记录与旧版文件清单不符。");
            if (existed)
            {
                var source = Managed(backup, item.Key);
                var hash = item.Key == Manifest ? (string)task["oldManifestHash"] : new Entry((Json)old[item.Key]).Hash;
                Verify(source, hash);
                if (Matches(target, hash)) continue; // A locked destination may already be unchanged.
                Directory.CreateDirectory(Path.GetDirectoryName(target));
                var tmp = Contained(install, item.Key + ".windy-restore-" + Guid.NewGuid().ToString("N"));
                try { File.Copy(source, tmp); Move(tmp, target); }
                finally { if (File.Exists(tmp)) File.Delete(tmp); }
            }
            else File.Delete(target);
        }
    }

    private static Process Restart(string install, string work, bool success)
    {
        var start = new ProcessStartInfo(Managed(install, Program)) { UseShellExecute = false, WorkingDirectory = install };
        start.EnvironmentVariables["PYINSTALLER_RESET_ENVIRONMENT"] = "1";
        start.EnvironmentVariables["WINDY_SKIP_UPDATE_CHECK"] = "1";
        if (success) start.EnvironmentVariables["WINDY_UPDATE_TASK"] = work;
        else start.EnvironmentVariables.Remove("WINDY_UPDATE_TASK");
        return Process.Start(start);
    }

    private static void StopChild(Process child)
    {
        if (child == null || child.HasExited) return;
        var tool = Path.Combine(Environment.SystemDirectory, "taskkill.exe");
        var start = new ProcessStartInfo(tool, "/PID " + child.Id + " /T /F") { UseShellExecute = false, CreateNoWindow = true };
        using (var killer = Process.Start(start))
        {
            if (!killer.WaitForExit(20000) || !child.WaitForExit(20000))
                throw new IOException("新版进程尚未退出，无法恢复。");
        }
    }

    private static void State(string work, Json task, string state)
    {
        task["state"] = state;
        task["helperPid"] = Process.GetCurrentProcess().Id;
        WriteJson(work, "task.json", task);
    }

    private static void Run(string work, Json task, bool recover)
    {
        string install = (string)task["install"];
        string key = (string)task["lockKey"];
        Require(DigestPattern.IsMatch(key) && Equals(task["schemaVersion"], 1) &&
            task["parentPid"] is int && Path.GetFullPath(install) == install &&
            String.Equals(Directory.GetParent(work).FullName, install, StringComparison.OrdinalIgnoreCase) &&
            Path.GetFileName(work).StartsWith(".windy-update-", StringComparison.Ordinal),
            "更新任务路径无效。");
        for (var dir = new DirectoryInfo(work); dir != null; dir = dir.Parent) RejectLink(dir.FullName);
        object prior;
        if (task.TryGetValue("helperPid", out prior) && (int)prior != Process.GetCurrentProcess().Id && Alive((int)prior))
            throw new IOException("另一更新进程仍在运行。");

        if (recover)
        {
            // The restarting client may itself be one of the files to restore.
            int launcher;
            if (Int32.TryParse(Environment.GetEnvironmentVariable("WINDY_RECOVERY_PARENT_PID"), out launcher))
            {
                Environment.SetEnvironmentVariable("WINDY_RECOVERY_PARENT_PID", null);
                var wait = Stopwatch.StartNew();
                while (Alive(launcher) && wait.ElapsedMilliseconds < 60000) Thread.Sleep(100);
                Require(!Alive(launcher), "恢复启动程序未正常退出。");
            }
            using (new InstallLock(key)) { Restore(work, install, task); State(work, task, "restored"); }
            Restart(install, work, false);
            return;
        }

        State(work, task, "waiting");
        WriteJson(work, "ready.json", new Json { { "pid", task["helperPid"] } });
        var timer = Stopwatch.StartNew();
        while (Alive((int)task["parentPid"]) && timer.ElapsedMilliseconds < 60000 && !File.Exists(Contained(work, "cancel")))
            Thread.Sleep(100);
        if (Alive((int)task["parentPid"]) || File.Exists(Contained(work, "cancel")))
        {
            State(work, task, "cancelled");
            return;
        }

        Process child = null;
        bool started = false;
        try
        {
            using (new InstallLock(key))
            {
                State(work, task, "replacing");
                started = true;
                ReplaceFiles(work, install, task);
                State(work, task, "restarting");
            }
            child = Restart(install, work, true);
            timer.Restart();
            while (timer.ElapsedMilliseconds < 90000 && !child.HasExited)
            {
                if (File.Exists(Contained(work, "started.json")))
                {
                    var ack = ReadJson(work, "started.json", SmallJson);
                    if (Equals(ack["buildId"], task["buildId"]) && ack["pid"] is int && Alive((int)ack["pid"]))
                    {
                        State(work, task, "complete");
                        // Main cleans the workspace after this process exits. Keep backups
                        // until complete is written and a normal start can clean them.
                        return;
                    }
                }
                Thread.Sleep(100);
            }
            throw new IOException("新版未能启动，正在恢复旧版。");
        }
        catch
        {
            if (started)
            {
                State(work, task, "recovering");
                StopChild(child);
                using (new InstallLock(key)) { Restore(work, install, task); State(work, task, "restored"); }
                Restart(install, work, false);
            }
            throw;
        }
        finally { if (child != null) child.Dispose(); }
    }

    [STAThread]
    private static int Main(string[] args)
    {
        if (args.Length == 0 || args.Length > 2 || (args.Length == 2 && args[1] != "--recover")) return 2;
        string work = Path.GetFullPath(args[0]);
        // The app starts only its copy of the helper inside this transaction.
        if (!String.Equals(Path.GetDirectoryName(Application.ExecutablePath), work, StringComparison.OrdinalIgnoreCase) ||
            !Path.GetFileName(work).StartsWith(".windy-update-", StringComparison.Ordinal)) return 2;
        Json task = null;
        try
        {
            task = ReadJson(work, "task.json", SmallJson);
            Run(work, task, args.Length == 2);
            return 0;
        }
        catch (Exception error)
        {
            try { File.WriteAllText(Contained(work, "error.log"), error.ToString(), Utf8); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
            string message = task != null && task.ContainsKey("state") && Equals(task["state"], "restored")
                ? "更新未完成，已恢复旧版。请稍后重试，或从网站下载完整安装包。"
                : "更新未完成。请保留下面目录中的备份和日志，联系维护者协助恢复。";
            MessageBox.Show(message + "\n\n备份及日志：" + work, "WindyTranslator 更新",
                MessageBoxButtons.OK, MessageBoxIcon.Error);
            return 1;
        }
    }
}
