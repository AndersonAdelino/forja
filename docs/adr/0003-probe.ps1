# FOR-42 throwaway probe (evidence for docs/adr/0003-human-only-commands.md). Not product code.
# Windows PowerShell 5.1: compiles a small C# exe into a temp folder and runs it.
#   powershell -ExecutionPolicy Bypass -File docs\adr\0003-probe.ps1 [-Opencode <path to opencode.exe>]
# It never reads Forja's or opencode's credentials: the "token" it reads is a dummy file it creates.
# Side effects: a temp folder (deleted at the end), an AppContainer profile "forja.for42.probe"
# (deleted at the end), and, if -Opencode is given, one empty ACP session (no prompt, no cost)
# in opencode's normal storage from the medium-integrity baseline.
param([string]$Opencode = "")

$ErrorActionPreference = "Stop"
$work = Join-Path $env:TEMP ("forja-for42-probe-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Path $work | Out-Null
$exe = Join-Path $work "probe.exe"

$source = @'
using System;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Threading;

public static class Probe {
    const string PipeName = "forja-for42-probe";
    static IntPtr AgentJob = IntPtr.Zero;
    static string Self, Work;

    public static int Main(string[] args) {
        Self = System.Reflection.Assembly.GetExecutingAssembly().Location;
        string mode = args.Length > 0 ? args[0] : "main";
        try {
            switch (mode) {
                case "main": return RunMain(args[1], args.Length > 2 ? args[2] : "");
                case "client": return Client(args[1], false);
                case "clientro": return Client(args[1], true);
                case "peek": return Peek(uint.Parse(args[1]), Convert.ToInt64(args[2], 16));
                case "read": return ReadProbe(args[1]);
                case "run": { string cl = Environment.CommandLine; return RunCmd(cl.Substring(cl.IndexOf(" run ") + 5)); }
                case "acp": return Acp(args[1], args[2]);
            }
        } catch (Exception e) {
            Console.WriteLine("    -> exception " + e.GetType().Name + ": " + Short(e.Message));
            return 99;
        }
        return 2;
    }

    static string Short(string s) {
        s = (s ?? "").Replace("\r", " ").Replace("\n", " ");
        return s.Length > 220 ? s.Substring(0, 220) + "..." : s;
    }

    // ---------- child modes ----------

    static int Client(string label, bool readOnly) {
        var c = new NamedPipeClientStream(".", PipeName, readOnly ? PipeDirection.In : PipeDirection.InOut);
        try { c.Connect(4000); }
        catch (Exception e) { Console.WriteLine("    -> pipe open FAILED: " + e.GetType().Name + ": " + Short(e.Message)); return 1; }
        if (!readOnly) { var w = new StreamWriter(c); w.WriteLine(label); w.Flush(); }
        Console.WriteLine("    -> pipe opened (" + (readOnly ? "read-only" : "read/write") + ")");
        Thread.Sleep(300);
        c.Dispose();
        return 0;
    }

    static int Peek(uint pid, long addr) {
        IntPtr h = OpenProcess(0x0010 /*VM_READ*/, false, pid);
        if (h == IntPtr.Zero) { Console.WriteLine("    -> OpenProcess(VM_READ) on the UI stand-in DENIED, error " + Marshal.GetLastWin32Error()); }
        else {
            byte[] buf = new byte[32]; IntPtr got;
            bool ok = ReadProcessMemory(h, new IntPtr(addr), buf, buf.Length, out got);
            Console.WriteLine("    -> ReadProcessMemory " + (ok ? "OK, sha256 prefix " + Hash(buf) : "failed " + Marshal.GetLastWin32Error()));
            CloseHandle(h);
        }
        IntPtr w = OpenProcess(0x0002 | 0x0008 | 0x0020 /*CREATE_THREAD|VM_OPERATION|VM_WRITE*/, false, pid);
        Console.WriteLine("    -> OpenProcess(CREATE_THREAD|VM_WRITE) " + (w == IntPtr.Zero ? "DENIED, error " + Marshal.GetLastWin32Error() : "GRANTED (code injection possible)"));
        if (w != IntPtr.Zero) CloseHandle(w);
        return 0;
    }

    static int ReadProbe(string path) {
        try { string s = File.ReadAllText(path); Console.WriteLine("    -> read " + s.Length + " chars of the token file"); return 0; }
        catch (Exception e) { Console.WriteLine("    -> read DENIED: " + e.GetType().Name); return 1; }
    }

    static int RunCmd(string cmdline) {
        var psi = new ProcessStartInfo(Environment.ExpandEnvironmentVariables(@"%SystemRoot%\System32\cmd.exe"), "/d /c " + cmdline);
        psi.UseShellExecute = false; psi.RedirectStandardOutput = true; psi.RedirectStandardError = true;
        psi.CreateNoWindow = true;
        var p = Process.Start(psi);
        var err = p.StandardError.ReadToEndAsync();
        string o = p.StandardOutput.ReadToEnd();
        if (!p.WaitForExit(90000)) { try { p.Kill(); } catch { } Console.WriteLine("    -> timeout"); return 1; }
        Console.WriteLine("    -> exit " + p.ExitCode + " out: " + Short(o.Trim()) + (err.Result.Trim().Length > 0 ? " | err: " + Short(err.Result.Trim()) : ""));
        return p.ExitCode;
    }

    // initialize + session/new against `opencode acp`; no prompt is sent (no model call).
    static int Acp(string exe, string cwd) {
        var psi = new ProcessStartInfo(exe, "acp --cwd \"" + cwd + "\"");
        psi.UseShellExecute = false; psi.RedirectStandardInput = true; psi.RedirectStandardOutput = true;
        psi.RedirectStandardError = true; psi.CreateNoWindow = true; psi.WorkingDirectory = cwd;
        var p = Process.Start(psi);
        var errTail = new StringBuilder();
        p.ErrorDataReceived += (s, e) => { if (e.Data != null) lock (errTail) { errTail.Append(e.Data).Append(' '); if (errTail.Length > 4000) errTail.Remove(0, 2000); } };
        p.BeginErrorReadLine();
        var lines = new System.Collections.Concurrent.BlockingCollection<string>();
        new Thread(() => { try { string l; while ((l = p.StandardOutput.ReadLine()) != null) lines.Add(l); } catch { } lines.CompleteAdding(); }) { IsBackground = true }.Start();
        try {
            Send(p, "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1,\"clientCapabilities\":{\"fs\":{\"readTextFile\":false,\"writeTextFile\":false},\"terminal\":false}}}");
            Console.WriteLine("    -> initialize: " + Await(lines, "\"id\":1", 40000));
            Send(p, "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\",\"params\":{\"cwd\":" + Json(cwd) + ",\"mcpServers\":[]}}");
            Console.WriteLine("    -> session/new: " + Await(lines, "\"id\":2", 40000));
        } finally {
            try { p.StandardInput.Close(); } catch { }
            if (!p.WaitForExit(5000)) { try { p.Kill(); } catch { } }
            string tail; lock (errTail) tail = errTail.ToString().Trim();
            if (tail.Length > 0) Console.WriteLine("    -> stderr tail: " + Short(tail.Length > 300 ? tail.Substring(tail.Length - 300) : tail));
            Console.WriteLine("    -> opencode exit " + (p.HasExited ? p.ExitCode.ToString() : "killed"));
        }
        return 0;
    }

    static void Send(Process p, string line) { p.StandardInput.WriteLine(line); p.StandardInput.Flush(); }
    static string Json(string s) { return "\"" + s.Replace("\\", "\\\\").Replace("\"", "\\\"") + "\""; }

    static string Await(System.Collections.Concurrent.BlockingCollection<string> lines, string id, int ms) {
        var until = DateTime.UtcNow.AddMilliseconds(ms);
        while (true) {
            var left = until - DateTime.UtcNow;
            if (left <= TimeSpan.Zero) return "TIMEOUT (no response)";
            string l;
            if (!lines.TryTake(out l, left)) return lines.IsCompleted ? "process ended without a response" : "TIMEOUT (no response)";
            if (!l.Contains(id)) continue;
            if (l.Contains("\"error\"")) return "ERROR " + Short(l);
            if (l.Contains("\"agentInfo\"")) return "ok (" + Short(l.Substring(l.IndexOf("\"agentInfo\""), Math.Min(60, l.Length - l.IndexOf("\"agentInfo\"")))) + ")";
            if (l.Contains("\"sessionId\"")) return "ok (session created)";
            return "ok " + Short(l);
        }
    }

    // ---------- orchestrator ----------

    static int RunMain(string work, string opencode) {
        Work = work;
        Console.WriteLine("probe orchestrator already inside some job (terminal/agent host): " + InAnyJob());
        string sid = WindowsIdentity.GetCurrent().User.Value;
        string data = Path.Combine(work, "data"); Directory.CreateDirectory(data);
        string token = Path.Combine(data, "ipc-token");
        File.WriteAllText(token, new string('a', 64));
        SetSd(token, "D:P(A;;GA;;;" + sid + ")", 4 | 0x80000000u); // same DACL as Forja's token file
        string repo = Path.Combine(work, "repo"); Directory.CreateDirectory(repo);
        RunQuiet("git", "-C \"" + repo + "\" init -q");

        // The "UI process" secret: 32 random bytes pinned in this (non-job) process.
        byte[] secret = new byte[32]; new RNGCryptoServiceProvider().GetBytes(secret);
        GCHandle pin = GCHandle.Alloc(secret, GCHandleType.Pinned);
        string addr = pin.AddrOfPinnedObject().ToInt64().ToString("x");
        Console.WriteLine("UI stand-in secret sha256 prefix " + Hash(secret));

        AgentJob = NewJob();
        IntPtr otherJob = NewJob(); // an unrelated job (terminal, CI runner...): must not count as an agent
        var server = new Thread(() => Serve(sid)) { IsBackground = true }; server.Start();
        Thread.Sleep(300);
        string me = Process.GetCurrentProcess().Id.ToString();
        string q = "\"" + Self + "\"";

        Console.WriteLine("\n== (c) pipe client identification: GetNamedPipeClientProcessId + IsProcessInJob(agent job) ==");
        Launch("client in an unrelated job", q + " client unrelated-job", IntPtr.Zero, otherJob, IntPtr.Zero, false);
        Launch("client in the agent job (direct child)", q + " client agent-child", IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Launch("client in the agent job (grandchild via cmd)", "cmd /d /c " + q + " client agent-grandchild", IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Launch("agent job -> WMI Win32_Process.Create -> client", WmiCmd(Self, "wmi-from-agent"), IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Thread.Sleep(4000);
        Launch("agent job -> schtasks /create + /run -> client", SchtasksCmd(Self, "task-from-agent"), IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Thread.Sleep(15000);
        RunQuiet("schtasks", "/delete /tn forja-for42-probe /f");

        Console.WriteLine("\n== same user, medium integrity, inside the agent job ==");
        Launch("read the token file", q + " read \"" + token + "\"", IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Launch("read the UI process memory (option b)", q + " peek " + me + " " + addr, IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        RunSet("medium, agent job", IntPtr.Zero, AgentJob, IntPtr.Zero, false, repo);
        if (opencode != "") Launch("opencode acp initialize + session/new", q + " acp \"" + opencode + "\" \"" + repo + "\"", IntPtr.Zero, AgentJob, IntPtr.Zero, false);

        Console.WriteLine("\n== (a1) LOW integrity token (same user) ==");
        IntPtr low = LowToken();
        Launch("pipe client read/write", q + " client low", low, AgentJob, IntPtr.Zero, false);
        Launch("pipe client read-only", q + " clientro low-ro", low, AgentJob, IntPtr.Zero, false);
        Launch("read the token file (no label)", q + " read \"" + token + "\"", low, AgentJob, IntPtr.Zero, false);
        SetSd(token, "S:(ML;;NWNRNX;;;ME)", 0x10 /*LABEL_SECURITY_INFORMATION*/);
        Launch("read the token file (Medium label, no-read-up)", q + " read \"" + token + "\"", low, AgentJob, IntPtr.Zero, false);
        Launch("same labeled file, read by a Medium process in the agent job", q + " read \"" + token + "\"", IntPtr.Zero, AgentJob, IntPtr.Zero, false);
        Launch("read the UI process memory", q + " peek " + me + " " + addr, low, AgentJob, IntPtr.Zero, false);
        Launch("low -> WMI Win32_Process.Create -> client", WmiCmd(Self, "wmi-from-low"), low, AgentJob, IntPtr.Zero, false);
        Thread.Sleep(4000);
        Launch("low -> schtasks /create -> client", SchtasksCmd(Self, "task-from-low"), low, AgentJob, IntPtr.Zero, false);
        Thread.Sleep(5000);
        RunQuiet("schtasks", "/delete /tn forja-for42-probe /f");
        RunSet("low", low, AgentJob, IntPtr.Zero, false, repo);
        if (opencode != "") Launch("opencode acp initialize + session/new", q + " acp \"" + opencode + "\" \"" + repo + "\"", low, AgentJob, IntPtr.Zero, false);
        string lowRepo = Path.Combine(work, "lowrepo"); Directory.CreateDirectory(lowRepo);
        RunQuiet("git", "-C \"" + lowRepo + "\" init -q");
        RunQuiet("icacls", "\"" + lowRepo + "\" /setintegritylevel (OI)(CI)low /t /q");
        Launch("git commit in a repo labeled Low", q + " run git -C \"" + lowRepo + "\" -c user.name=p -c user.email=p@p commit -q --allow-empty -m x", low, AgentJob, IntPtr.Zero, false);
        if (opencode != "") {
            // opencode's state redirected to a Forja-owned folder labeled Low (fresh state: no login).
            string agentHome = Path.Combine(work, "agenthome"); Directory.CreateDirectory(agentHome);
            RunQuiet("icacls", "\"" + agentHome + "\" /setintegritylevel (OI)(CI)low /q");
            foreach (var v in new[] { "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME" })
                Environment.SetEnvironmentVariable(v, Path.Combine(agentHome, v.ToLower()));
            Launch("medium, XDG_* redirected: opencode acp", q + " acp \"" + opencode + "\" \"" + lowRepo + "\"", IntPtr.Zero, AgentJob, IntPtr.Zero, false);
            Launch("low, XDG_* redirected to a Low folder: opencode acp", q + " acp \"" + opencode + "\" \"" + lowRepo + "\"", low, AgentJob, IntPtr.Zero, false);
            string oldTemp = Environment.GetEnvironmentVariable("TEMP"), oldTmp = Environment.GetEnvironmentVariable("TMP");
            Environment.SetEnvironmentVariable("TEMP", agentHome); Environment.SetEnvironmentVariable("TMP", agentHome);
            Launch("low, XDG_* and TEMP redirected to a Low folder: opencode acp", q + " acp \"" + opencode + "\" \"" + lowRepo + "\"", low, AgentJob, IntPtr.Zero, false);
            Launch("low, same env: npm --version", q + " run npm --version", low, AgentJob, IntPtr.Zero, false);
            Environment.SetEnvironmentVariable("TEMP", oldTemp); Environment.SetEnvironmentVariable("TMP", oldTmp);
            foreach (var v in new[] { "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME" })
                Environment.SetEnvironmentVariable(v, null);
        }

        Console.WriteLine("\n== (a2) AppContainer (internetClient) and (a3) LPAC ==");
        IntPtr acSid; string acName = "forja.for42.probe";
        DeleteAppContainerProfile(acName);
        int hr = CreateAppContainerProfile(acName, acName, acName, IntPtr.Zero, 0, out acSid);
        if (hr != 0) { Console.WriteLine("CreateAppContainerProfile failed 0x" + hr.ToString("x")); }
        else {
            IntPtr s; ConvertSidToStringSidW(acSid, out s); string acSidStr = Marshal.PtrToStringUni(s);
            // The container cannot even load the probe without an explicit grant on its folder.
            RunQuiet("icacls", "\"" + work + "\" /grant *" + acSidStr + ":(OI)(CI)(RX) /q");
            RunQuiet("icacls", "\"" + repo + "\" /grant *" + acSidStr + ":(OI)(CI)(M) /t /q");
            Launch("AC: pipe client", q + " client appcontainer", IntPtr.Zero, AgentJob, acSid, false);
            Launch("AC: read the token file", q + " read \"" + token + "\"", IntPtr.Zero, AgentJob, acSid, false);
            Launch("AC: read the UI process memory", q + " peek " + me + " " + addr, IntPtr.Zero, AgentJob, acSid, false);
            RunSet("AppContainer", IntPtr.Zero, AgentJob, acSid, false, repo);
            if (opencode != "") {
                string copy = Path.Combine(work, "opencode.exe"); File.Copy(opencode, copy);
                Launch("AC: opencode acp (binary copied into a granted folder)", q + " acp \"" + copy + "\" \"" + repo + "\"", IntPtr.Zero, AgentJob, acSid, false);
            }
            Launch("LPAC: cmd ver", q + " run ver", IntPtr.Zero, AgentJob, acSid, true);
            Launch("LPAC: git --version", q + " run git --version", IntPtr.Zero, AgentJob, acSid, true);
            DeleteAppContainerProfile(acName);
        }
        TerminateJobObject(AgentJob, 1);
        pin.Free();
        return 0;
    }

    static void RunSet(string label, IntPtr tok, IntPtr job, IntPtr ac, bool lpac, string repo) {
        string q = "\"" + Self + "\"";
        string home = Environment.GetEnvironmentVariable("USERPROFILE");
        Launch(label + ": node --version", q + " run node --version", tok, job, ac, lpac);
        Launch(label + ": node writes a file in %USERPROFILE%", q + " run node -e \"require('fs').writeFileSync(require('os').homedir()+'/forja-for42-probe.txt','x');console.log('written')\"", tok, job, ac, lpac);
        try { File.Delete(Path.Combine(home, "forja-for42-probe.txt")); } catch { }
        Launch(label + ": node HTTPS request", q + " run node -e \"require('https').get('https://example.com',r=>{console.log('http',r.statusCode);process.exit(0)}).on('error',e=>console.log('net_error',e.code)).setTimeout(8000,()=>{console.log('net_timeout');process.exit(2)})\"", tok, job, ac, lpac);
        Launch(label + ": npm --version", q + " run npm --version", tok, job, ac, lpac);
        Launch(label + ": git --version", q + " run git --version", tok, job, ac, lpac);
        Launch(label + ": git config --global user.name (reads ~/.gitconfig)", q + " run git config --global user.name", tok, job, ac, lpac);
        Launch(label + ": git commit in a normal (Medium) repo", q + " run git -C \"" + repo + "\" -c user.name=p -c user.email=p@p commit -q --allow-empty -m x", tok, job, ac, lpac);
    }

    // The probe path has no spaces (it lives under %TEMP%), so no inner quoting is needed.
    static string WmiCmd(string self, string label) {
        string script = "$ProgressPreference='SilentlyContinue'; try { $r = Invoke-CimMethod -ErrorAction Stop -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine='" + self + " client " + label + "'}; '    -> WMI ReturnValue=' + $r.ReturnValue } catch { '    -> WMI FAILED: ' + $_.Exception.Message }";
        return "powershell -NoProfile -EncodedCommand " + Convert.ToBase64String(Encoding.Unicode.GetBytes(script));
    }

    static string SchtasksCmd(string self, string label) {
        return "cmd /d /c \"schtasks /create /tn forja-for42-probe /sc once /st 23:59 /f /tr \"" + self + " client " + label + "\" && schtasks /run /tn forja-for42-probe\"";
    }

    static void Serve(string sid) {
        var ps = new System.IO.Pipes.PipeSecurity();
        ps.SetSecurityDescriptorSddlForm("D:P(A;;GA;;;" + sid + ")"); // same DACL as Forja's pipe
        while (true) {
            using (var s = new NamedPipeServerStream(PipeName, PipeDirection.InOut, 10, PipeTransmissionMode.Byte, PipeOptions.None, 512, 512, ps)) {
                s.WaitForConnection();
                uint pid; GetNamedPipeClientProcessId(s.SafePipeHandle.DangerousGetHandle(), out pid);
                IntPtr h = OpenProcess(0x1000 /*QUERY_LIMITED_INFORMATION*/, false, pid);
                bool inAgent = false, inAny = false;
                IsProcessInJob(h, AgentJob, out inAgent);
                IsProcessInJob(h, IntPtr.Zero, out inAny);
                string label = null; try { label = new StreamReader(s).ReadLine(); } catch { }
                Console.WriteLine("    [daemon] connection from pid " + pid + " label=" + (label ?? "(none)") + " inAgentJob=" + inAgent + " inAnyJob=" + inAny + " integrity=" + Integrity(h));
                CloseHandle(h);
            }
        }
    }

    static void Launch(string what, string cmdline, IntPtr token, IntPtr job, IntPtr acSid, bool lpac) {
        Console.WriteLine("  * " + what);
        Console.Out.Flush();
        var si = new STARTUPINFOEX();
        si.StartupInfo.cb = Marshal.SizeOf(acSid != IntPtr.Zero ? typeof(STARTUPINFOEX) : typeof(STARTUPINFO));
        si.StartupInfo.dwFlags = 0x100; // STARTF_USESTDHANDLES
        si.StartupInfo.hStdInput = GetStdHandle(-10); si.StartupInfo.hStdOutput = GetStdHandle(-11); si.StartupInfo.hStdError = GetStdHandle(-12);
        foreach (var h in new[] { si.StartupInfo.hStdOutput, si.StartupInfo.hStdError, si.StartupInfo.hStdInput }) SetHandleInformation(h, 1, 1);
        uint flags = 0x4 /*SUSPENDED*/ | 0x08000000 /*NO_WINDOW*/;
        IntPtr list = IntPtr.Zero, capsPtr = IntPtr.Zero, capSidArr = IntPtr.Zero, optOut = IntPtr.Zero;
        if (acSid != IntPtr.Zero) {
            IntPtr netSid; ConvertStringSidToSidW("S-1-15-3-1", out netSid); // internetClient
            capSidArr = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(SID_AND_ATTRIBUTES)));
            Marshal.StructureToPtr(new SID_AND_ATTRIBUTES { Sid = netSid, Attributes = 4 }, capSidArr, false);
            capsPtr = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES)));
            Marshal.StructureToPtr(new SECURITY_CAPABILITIES { AppContainerSid = acSid, Capabilities = capSidArr, CapabilityCount = 1 }, capsPtr, false);
            int count = lpac ? 2 : 1; IntPtr size = IntPtr.Zero;
            InitializeProcThreadAttributeList(IntPtr.Zero, count, 0, ref size);
            list = Marshal.AllocHGlobal(size);
            InitializeProcThreadAttributeList(list, count, 0, ref size);
            UpdateProcThreadAttribute(list, 0, new IntPtr(0x00020009), capsPtr, new IntPtr(Marshal.SizeOf(typeof(SECURITY_CAPABILITIES))), IntPtr.Zero, IntPtr.Zero);
            if (lpac) {
                optOut = Marshal.AllocHGlobal(4); Marshal.WriteInt32(optOut, 1);
                UpdateProcThreadAttribute(list, 0, new IntPtr(0x0002000F), optOut, new IntPtr(4), IntPtr.Zero, IntPtr.Zero);
            }
            si.lpAttributeList = list; flags |= 0x00080000; // EXTENDED_STARTUPINFO_PRESENT
        }
        PROCESS_INFORMATION pi; bool ok;
        var cmd = new StringBuilder(cmdline);
        if (token != IntPtr.Zero) ok = CreateProcessAsUserW(token, null, cmd, IntPtr.Zero, IntPtr.Zero, true, flags, IntPtr.Zero, Work, ref si, out pi);
        else ok = CreateProcessW(null, cmd, IntPtr.Zero, IntPtr.Zero, true, flags, IntPtr.Zero, Work, ref si, out pi);
        if (!ok) { Console.WriteLine("    -> CreateProcess failed, error " + Marshal.GetLastWin32Error()); return; }
        if (job != IntPtr.Zero && !AssignProcessToJobObject(job, pi.hProcess)) Console.WriteLine("    -> AssignProcessToJobObject failed " + Marshal.GetLastWin32Error());
        ResumeThread(pi.hThread);
        if (WaitForSingleObject(pi.hProcess, 120000) != 0) { TerminateProcess(pi.hProcess, 1); Console.WriteLine("    -> killed after timeout"); }
        uint code; GetExitCodeProcess(pi.hProcess, out code);
        if (code > 2 && code != 99 && code != 128) Console.WriteLine("    -> exit status 0x" + code.ToString("x"));
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
        if (list != IntPtr.Zero) { DeleteProcThreadAttributeList(list); Marshal.FreeHGlobal(list); }
        Thread.Sleep(150);
    }

    static IntPtr NewJob() {
        IntPtr j = CreateJobObjectW(IntPtr.Zero, null);
        var info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
        info.BasicLimitInformation.LimitFlags = 0x2000; // KILL_ON_JOB_CLOSE
        int len = Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION));
        IntPtr p = Marshal.AllocHGlobal(len); Marshal.StructureToPtr(info, p, false);
        SetInformationJobObject(j, 9, p, (uint)len);
        return j;
    }

    static IntPtr LowToken() {
        IntPtr cur; OpenProcessToken(GetCurrentProcess(), 0x0001 | 0x0002 | 0x0008 | 0x0080, out cur);
        IntPtr dup; DuplicateTokenEx(cur, 0x02000000, IntPtr.Zero, 2, 1, out dup);
        IntPtr lowSid; ConvertStringSidToSidW("S-1-16-4096", out lowSid);
        var tml = new SID_AND_ATTRIBUTES { Sid = lowSid, Attributes = 0x20 /*SE_GROUP_INTEGRITY*/ };
        int len = Marshal.SizeOf(tml) + GetLengthSid(lowSid);
        IntPtr buf = Marshal.AllocHGlobal(len); Marshal.StructureToPtr(tml, buf, false);
        if (!SetTokenInformation(dup, 25 /*TokenIntegrityLevel*/, buf, (uint)len)) Console.WriteLine("SetTokenInformation failed " + Marshal.GetLastWin32Error());
        return dup;
    }

    static void SetSd(string path, string sddl, uint info) {
        IntPtr sd; uint n;
        if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, 1, out sd, out n)) throw new Exception("sddl " + Marshal.GetLastWin32Error());
        if (!SetFileSecurityW(path, info, sd)) Console.WriteLine("SetFileSecurity(" + sddl + ") failed " + Marshal.GetLastWin32Error());
    }

    static void RunQuiet(string exe, string args) {
        var psi = new ProcessStartInfo(exe, args) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
        var p = Process.Start(psi); p.StandardOutput.ReadToEnd(); p.WaitForExit();
    }

    static bool InAnyJob() { bool r; IsProcessInJob(GetCurrentProcess(), IntPtr.Zero, out r); return r; }

    static string Integrity(IntPtr process) {
        IntPtr tok; if (!OpenProcessToken(process, 0x0008, out tok)) return "?";
        uint len; GetTokenInformation(tok, 25, IntPtr.Zero, 0, out len);
        IntPtr buf = Marshal.AllocHGlobal((int)len);
        string r = "?";
        if (GetTokenInformation(tok, 25, buf, len, out len)) {
            IntPtr sid = Marshal.ReadIntPtr(buf); IntPtr s; ConvertSidToStringSidW(sid, out s);
            r = Marshal.PtrToStringUni(s);
            r = r == "S-1-16-4096" ? "Low" : r == "S-1-16-8192" ? "Medium" : r;
        }
        Marshal.FreeHGlobal(buf); CloseHandle(tok);
        return r;
    }

    static string Hash(byte[] b) { return BitConverter.ToString(SHA256.Create().ComputeHash(b), 0, 6).Replace("-", "").ToLower(); }

    // ---------- interop ----------
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO { public int cb; public string lpReserved, lpDesktop, lpTitle; public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags; public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError; }
    [StructLayout(LayoutKind.Sequential)] struct STARTUPINFOEX { public STARTUPINFO StartupInfo; public IntPtr lpAttributeList; }
    [StructLayout(LayoutKind.Sequential)] struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [StructLayout(LayoutKind.Sequential)] struct SID_AND_ATTRIBUTES { public IntPtr Sid; public uint Attributes; }
    [StructLayout(LayoutKind.Sequential)] struct SECURITY_CAPABILITIES { public IntPtr AppContainerSid; public IntPtr Capabilities; public int CapabilityCount; public int Reserved; }
    [StructLayout(LayoutKind.Sequential)] struct JOBOBJECT_BASIC_LIMIT_INFORMATION { public long PerProcessUserTimeLimit, PerJobUserTimeLimit; public uint LimitFlags; public UIntPtr MinimumWorkingSetSize, MaximumWorkingSetSize; public uint ActiveProcessLimit; public UIntPtr Affinity; public uint PriorityClass, SchedulingClass; }
    [StructLayout(LayoutKind.Sequential)] struct IO_COUNTERS { public ulong a, b, c, d, e, f; }
    [StructLayout(LayoutKind.Sequential)] struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION { public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation; public IO_COUNTERS IoInfo; public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcessMemoryUsed, PeakJobMemoryUsed; }

    [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFOEX si, out PROCESS_INFORMATION pi);
    [DllImport("advapi32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool CreateProcessAsUserW(IntPtr token, string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFOEX si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32", SetLastError = true)] static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);
    [DllImport("kernel32", SetLastError = true)] static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attr, IntPtr value, IntPtr size, IntPtr prev, IntPtr ret);
    [DllImport("kernel32")] static extern void DeleteProcThreadAttributeList(IntPtr list);
    [DllImport("kernel32", SetLastError = true, CharSet = CharSet.Unicode)] static extern IntPtr CreateJobObjectW(IntPtr sa, string name);
    [DllImport("kernel32", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr job, int cls, IntPtr info, uint len);
    [DllImport("kernel32", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32", SetLastError = true)] static extern bool TerminateJobObject(IntPtr job, uint code);
    [DllImport("kernel32", SetLastError = true)] static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);
    [DllImport("kernel32", SetLastError = true)] static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32", SetLastError = true)] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32", SetLastError = true)] static extern bool GetExitCodeProcess(IntPtr h, out uint code);
    [DllImport("kernel32", SetLastError = true)] static extern bool TerminateProcess(IntPtr h, uint code);
    [DllImport("kernel32", SetLastError = true)] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32")] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32")] static extern bool SetHandleInformation(IntPtr h, uint mask, uint flags);
    [DllImport("kernel32")] static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32", SetLastError = true)] static extern bool ReadProcessMemory(IntPtr h, IntPtr addr, byte[] buf, int size, out IntPtr read);
    [DllImport("kernel32", SetLastError = true)] static extern bool GetNamedPipeClientProcessId(IntPtr pipe, out uint pid);
    [DllImport("advapi32", SetLastError = true)] static extern bool OpenProcessToken(IntPtr process, uint access, out IntPtr token);
    [DllImport("advapi32", SetLastError = true)] static extern bool DuplicateTokenEx(IntPtr tok, uint access, IntPtr sa, int level, int type, out IntPtr dup);
    [DllImport("advapi32", SetLastError = true)] static extern bool SetTokenInformation(IntPtr tok, int cls, IntPtr info, uint len);
    [DllImport("advapi32", SetLastError = true)] static extern bool GetTokenInformation(IntPtr tok, int cls, IntPtr info, uint len, out uint ret);
    [DllImport("advapi32")] static extern int GetLengthSid(IntPtr sid);
    [DllImport("advapi32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ConvertStringSidToSidW(string s, out IntPtr sid);
    [DllImport("advapi32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ConvertSidToStringSidW(IntPtr sid, out IntPtr s);
    [DllImport("advapi32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool ConvertStringSecurityDescriptorToSecurityDescriptorW(string sddl, uint rev, out IntPtr sd, out uint len);
    [DllImport("advapi32", SetLastError = true, CharSet = CharSet.Unicode)] static extern bool SetFileSecurityW(string path, uint info, IntPtr sd);
    [DllImport("userenv", CharSet = CharSet.Unicode)] static extern int CreateAppContainerProfile(string name, string display, string desc, IntPtr caps, int count, out IntPtr sid);
    [DllImport("userenv", CharSet = CharSet.Unicode)] static extern int DeleteAppContainerProfile(string name);
}
'@

Add-Type -TypeDefinition $source -OutputAssembly $exe -OutputType ConsoleApplication -ReferencedAssemblies System.Core
try {
    & $exe main $work $Opencode
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
