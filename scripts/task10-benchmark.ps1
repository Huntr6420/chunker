<#
.SYNOPSIS
    Task 10 Windows Method B release benchmark and Job Object smoke harness.

.DESCRIPTION
    Measures release CLI (`chunker.exe`) wall-clock elapsed time and Windows Job Object
    `PeakProcessMemoryUsed` across `split`, `verify`, and `merge` without sampling
    fallbacks or extra Rust dependencies.
#>
[CmdletBinding()]
param(
    [ValidateSet('Smoke', 'Matrix', 'All')]
    [string]$Mode = 'All',

    [string]$BinaryPath = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target\release\chunker.exe'),

    [string]$ScratchRoot = 'D:\',

    [string]$OutputDir = '',

    [int64]$TimeoutSeconds = 1800,

    [int]$MinFreeGiB = 40,

    [int]$Repeats = 3,

    [object[]]$Cases = $null
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Validate parameters and filesystem preconditions before creating directories or launching any process.
# Win32 WaitForSingleObject takes uint32 milliseconds where 0xFFFFFFFF means INFINITE.
$MaxTimeoutSeconds = [int64][Math]::Floor(([uint32]::MaxValue - 1) / 1000.0)
if ($TimeoutSeconds -le 0 -or $TimeoutSeconds -gt $MaxTimeoutSeconds) {
    throw "Invalid -TimeoutSeconds '$TimeoutSeconds': must be between 1 and $MaxTimeoutSeconds seconds (nonpositive values disable timeout and larger values overflow Win32 WaitForSingleObject milliseconds)."
}
if ($Repeats -le 0) {
    throw "Invalid -Repeats '$Repeats': must be at least 1."
}
if ($MinFreeGiB -lt 0) {
    throw "Invalid -MinFreeGiB '$MinFreeGiB': must be non-negative."
}

if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) {
    throw "Release CLI binary not found at '$BinaryPath'. Run 'cargo build --release -p cli' first."
}
$BinaryPath = (Resolve-Path -LiteralPath $BinaryPath).Path

if (-not (Test-Path -LiteralPath $ScratchRoot -PathType Container)) {
    throw "Scratch root '$ScratchRoot' does not exist or is not a directory."
}
$ScratchRoot = [System.IO.Path]::GetFullPath((Resolve-Path -LiteralPath $ScratchRoot).Path)

if ([string]::IsNullOrWhiteSpace($OutputDir)) {
    $OutputDir = Join-Path $env:TEMP ('chunker_task10_bench_' + [guid]::NewGuid().ToString('N'))
}
$OutputDir = [System.IO.Path]::GetFullPath($OutputDir)
if (Test-Path -LiteralPath $OutputDir -PathType Leaf) {
    throw "Invalid -OutputDir '$OutputDir': path exists and is a file, not a directory."
}
if (Test-Path -LiteralPath $OutputDir -PathType Container) {
    $existingItems = @([System.IO.Directory]::EnumerateFileSystemEntries($OutputDir))
    if ($existingItems.Count -gt 0) {
        throw "Invalid -OutputDir '$OutputDir': directory already exists and is non-empty ($($existingItems.Count) item(s)). Provide a fresh or empty directory."
    }
}

$csharp = @'
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;

namespace ChunkerTask10
{
    public sealed class MethodBResult
    {
        public int ExitCode { get; set; }
        public double ElapsedSeconds { get; set; }
        public ulong PeakProcessMemoryBytes { get; set; }
        public string Stdout { get; set; }
        public string Stderr { get; set; }
    }

    public static class JobRunner
    {
        private const uint CREATE_SUSPENDED = 0x00000004;
        private const uint CREATE_NO_WINDOW = 0x08000000;
        private const uint STARTF_USESTDHANDLES = 0x00000100;
        private const uint HANDLE_FLAG_INHERIT = 0x00000001;
        private const uint WAIT_OBJECT_0 = 0x00000000;
        private const uint WAIT_TIMEOUT = 0x00000102;
        private const int JobObjectExtendedLimitInformation = 9;
        private const uint GENERIC_READ = 0x80000000;
        private const uint FILE_SHARE_READ = 0x00000001;
        private const uint FILE_SHARE_WRITE = 0x00000002;
        private const uint OPEN_EXISTING = 3;

        [StructLayout(LayoutKind.Sequential)]
        private struct SECURITY_ATTRIBUTES
        {
            public uint nLength;
            public IntPtr lpSecurityDescriptor;
            [MarshalAs(UnmanagedType.Bool)]
            public bool bInheritHandle;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        private struct STARTUPINFO
        {
            public uint cb;
            public string lpReserved;
            public string lpDesktop;
            public string lpTitle;
            public uint dwX;
            public uint dwY;
            public uint dwXSize;
            public uint dwYSize;
            public uint dwXCountChars;
            public uint dwYCountChars;
            public uint dwFillAttribute;
            public uint dwFlags;
            public ushort wShowWindow;
            public ushort cbReserved2;
            public IntPtr lpReserved2;
            public IntPtr hStdInput;
            public IntPtr hStdOutput;
            public IntPtr hStdError;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct PROCESS_INFORMATION
        {
            public IntPtr hProcess;
            public IntPtr hThread;
            public uint dwProcessId;
            public uint dwThreadId;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct JOBOBJECT_BASIC_LIMIT_INFORMATION
        {
            public long PerProcessUserTimeLimit;
            public long PerJobUserTimeLimit;
            public uint LimitFlags;
            public UIntPtr MinimumWorkingSetSize;
            public UIntPtr MaximumWorkingSetSize;
            public uint ActiveProcessLimit;
            public UIntPtr Affinity;
            public uint PriorityClass;
            public uint SchedulingClass;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct IO_COUNTERS
        {
            public ulong ReadOperationCount;
            public ulong WriteOperationCount;
            public ulong OtherOperationCount;
            public ulong ReadTransferCount;
            public ulong WriteTransferCount;
            public ulong OtherTransferCount;
        }

        [StructLayout(LayoutKind.Sequential)]
        private struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
            public IO_COUNTERS IoInfo;
            public UIntPtr ProcessMemoryLimit;
            public UIntPtr JobMemoryLimit;
            public UIntPtr PeakProcessMemoryUsed;
            public UIntPtr PeakJobMemoryUsed;
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr CreateJobObjectW(IntPtr lpJobAttributes, string lpName);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool QueryInformationJobObject(
            IntPtr hJob,
            int jobObjectInfoClass,
            ref JOBOBJECT_EXTENDED_LIMIT_INFORMATION lpJobObjectInfo,
            uint cbJobObjectInfoLength,
            out uint lpReturnLength);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CreatePipe(
            out IntPtr hReadPipe,
            out IntPtr hWritePipe,
            ref SECURITY_ATTRIBUTES lpPipeAttributes,
            uint nSize);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetHandleInformation(
            IntPtr hObject,
            uint dwMask,
            uint dwFlags);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr CreateFileW(
            string lpFileName,
            uint dwDesiredAccess,
            uint dwShareMode,
            ref SECURITY_ATTRIBUTES lpSecurityAttributes,
            uint dwCreationDisposition,
            uint dwFlagsAndAttributes,
            IntPtr hTemplateFile);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CreateProcessW(
            string lpApplicationName,
            StringBuilder lpCommandLine,
            IntPtr lpProcessAttributes,
            IntPtr lpThreadAttributes,
            [MarshalAs(UnmanagedType.Bool)] bool bInheritHandles,
            uint dwCreationFlags,
            IntPtr lpEnvironment,
            string lpCurrentDirectory,
            ref STARTUPINFO lpStartupInfo,
            out PROCESS_INFORMATION lpProcessInformation);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern uint ResumeThread(IntPtr hThread);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern uint WaitForSingleObject(IntPtr hHandle, uint dwMilliseconds);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool GetExitCodeProcess(IntPtr hProcess, out uint lpExitCode);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool TerminateProcess(IntPtr hProcess, uint uExitCode);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool CloseHandle(IntPtr hObject);

        private static void SafeClose(ref IntPtr handle)
        {
            if (handle != IntPtr.Zero && handle != new IntPtr(-1))
            {
                CloseHandle(handle);
                handle = IntPtr.Zero;
            }
        }

        private static string QuoteWindowsArg(string arg)
        {
            if (arg == null) return "\"\"";
            if (arg.Length == 0) return "\"\"";
            bool needsQuotes = false;
            for (int i = 0; i < arg.Length; i++)
            {
                char c = arg[i];
                if (char.IsWhiteSpace(c) || c == '"')
                {
                    needsQuotes = true;
                    break;
                }
            }
            if (!needsQuotes) return arg;

            var sb = new StringBuilder();
            sb.Append('"');
            int backslashes = 0;
            for (int i = 0; i < arg.Length; i++)
            {
                char c = arg[i];
                if (c == '\\')
                {
                    backslashes++;
                }
                else if (c == '"')
                {
                    sb.Append('\\', backslashes * 2 + 1);
                    sb.Append('"');
                    backslashes = 0;
                }
                else
                {
                    if (backslashes > 0)
                    {
                        sb.Append('\\', backslashes);
                        backslashes = 0;
                    }
                    sb.Append(c);
                }
            }
            if (backslashes > 0)
            {
                sb.Append('\\', backslashes * 2);
            }
            sb.Append('"');
            return sb.ToString();
        }

        private static string BuildCommandLine(string exePath, string[] arguments)
        {
            var parts = new List<string>(1 + (arguments != null ? arguments.Length : 0));
            parts.Add(QuoteWindowsArg(exePath));
            if (arguments != null)
            {
                foreach (var a in arguments)
                {
                    parts.Add(QuoteWindowsArg(a));
                }
            }
            return string.Join(" ", parts);
        }

        private static string ReadAllPipe(IntPtr pipeHandle)
        {
            using (var safe = new SafeFileHandle(pipeHandle, ownsHandle: true))
            using (var fs = new FileStream(safe, FileAccess.Read, 65536, isAsync: false))
            using (var sr = new StreamReader(fs, Encoding.UTF8))
            {
                return sr.ReadToEnd();
            }
        }

        public static MethodBResult RunWithJob(
            string exePath,
            string[] arguments,
            string workingDirectory,
            long timeoutSeconds)
        {
            if (timeoutSeconds <= 0)
            {
                throw new ArgumentOutOfRangeException("timeoutSeconds", timeoutSeconds, "TimeoutSeconds must be positive.");
            }
            const ulong MaxTimeoutSeconds = (uint.MaxValue - 1u) / 1000UL;
            if ((ulong)timeoutSeconds > MaxTimeoutSeconds)
            {
                throw new ArgumentOutOfRangeException("timeoutSeconds", timeoutSeconds, "TimeoutSeconds exceeds maximum supported Win32 timeout (" + MaxTimeoutSeconds + " seconds).");
            }
            uint timeoutMs = checked((uint)((ulong)timeoutSeconds * 1000UL));

            if (IntPtr.Size == 8)
            {
                int expectedSize = Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION));
                if (expectedSize != 144)
                {
                    throw new InvalidOperationException("Unexpected JOBOBJECT_EXTENDED_LIMIT_INFORMATION x64 size: " + expectedSize);
                }
            }

            IntPtr hJob = IntPtr.Zero;
            IntPtr hNullIn = IntPtr.Zero;
            IntPtr hOutRead = IntPtr.Zero;
            IntPtr hOutWrite = IntPtr.Zero;
            IntPtr hErrRead = IntPtr.Zero;
            IntPtr hErrWrite = IntPtr.Zero;
            var pi = new PROCESS_INFORMATION();
            bool childCreated = false;
            bool childExited = false;

            try
            {
                hJob = CreateJobObjectW(IntPtr.Zero, null);
                if (hJob == IntPtr.Zero)
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateJobObjectW failed");
                }

                var sa = new SECURITY_ATTRIBUTES
                {
                    nLength = (uint)Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES)),
                    lpSecurityDescriptor = IntPtr.Zero,
                    bInheritHandle = true
                };

                if (!CreatePipe(out hOutRead, out hOutWrite, ref sa, 0))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "CreatePipe(stdout) failed");
                }
                if (!SetHandleInformation(hOutRead, HANDLE_FLAG_INHERIT, 0))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "SetHandleInformation(stdoutRead) failed");
                }

                if (!CreatePipe(out hErrRead, out hErrWrite, ref sa, 0))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "CreatePipe(stderr) failed");
                }
                if (!SetHandleInformation(hErrRead, HANDLE_FLAG_INHERIT, 0))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "SetHandleInformation(stderrRead) failed");
                }

                hNullIn = CreateFileW("NUL", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, ref sa, OPEN_EXISTING, 0, IntPtr.Zero);
                if (hNullIn == new IntPtr(-1) || hNullIn == IntPtr.Zero)
                {
                    int err = Marshal.GetLastWin32Error();
                    hNullIn = IntPtr.Zero;
                    throw new Win32Exception(err, "CreateFileW(NUL) failed");
                }

                var si = new STARTUPINFO
                {
                    cb = (uint)Marshal.SizeOf(typeof(STARTUPINFO)),
                    dwFlags = STARTF_USESTDHANDLES,
                    hStdInput = hNullIn,
                    hStdOutput = hOutWrite,
                    hStdError = hErrWrite
                };

                var cmdLine = new StringBuilder(BuildCommandLine(exePath, arguments));
                if (!CreateProcessW(
                    exePath,
                    cmdLine,
                    IntPtr.Zero,
                    IntPtr.Zero,
                    true,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    IntPtr.Zero,
                    workingDirectory,
                    ref si,
                    out pi))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateProcessW failed for " + exePath);
                }
                childCreated = true;

                // Close parent write/input ends immediately so EOF propagates when child exits.
                SafeClose(ref hOutWrite);
                SafeClose(ref hErrWrite);
                SafeClose(ref hNullIn);

                if (!AssignProcessToJobObject(hJob, pi.hProcess))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "AssignProcessToJobObject failed");
                }

                // Transfer ownership of read pipes to async readers before resuming child.
                IntPtr ownedOutRead = hOutRead;
                IntPtr ownedErrRead = hErrRead;
                hOutRead = IntPtr.Zero;
                hErrRead = IntPtr.Zero;

                Task<string> outTask = Task.Run(() => ReadAllPipe(ownedOutRead));
                Task<string> errTask = Task.Run(() => ReadAllPipe(ownedErrRead));

                var sw = Stopwatch.StartNew();
                uint suspendCount = ResumeThread(pi.hThread);
                if (suspendCount == uint.MaxValue)
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "ResumeThread failed");
                }

                uint waitRes = WaitForSingleObject(pi.hProcess, timeoutMs);
                sw.Stop();

                if (waitRes == WAIT_TIMEOUT)
                {
                    throw new TimeoutException("Timed out waiting for child process after " + timeoutSeconds + " seconds");
                }
                if (waitRes != WAIT_OBJECT_0)
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "WaitForSingleObject failed with code " + waitRes);
                }
                childExited = true;

                uint exitCode;
                if (!GetExitCodeProcess(pi.hProcess, out exitCode))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "GetExitCodeProcess failed");
                }

                var jobInfo = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION();
                uint infoLen = (uint)Marshal.SizeOf(typeof(JOBOBJECT_EXTENDED_LIMIT_INFORMATION));
                uint returnedLen;
                if (!QueryInformationJobObject(hJob, JobObjectExtendedLimitInformation, ref jobInfo, infoLen, out returnedLen))
                {
                    throw new Win32Exception(Marshal.GetLastWin32Error(), "QueryInformationJobObject(JobObjectExtendedLimitInformation) failed");
                }

                if (!Task.WaitAll(new Task[] { outTask, errTask }, 30000))
                {
                    throw new TimeoutException("Timed out draining child stdout/stderr pipes");
                }

                return new MethodBResult
                {
                    ExitCode = unchecked((int)exitCode),
                    ElapsedSeconds = sw.Elapsed.TotalSeconds,
                    PeakProcessMemoryBytes = jobInfo.PeakProcessMemoryUsed.ToUInt64(),
                    Stdout = outTask.Result,
                    Stderr = errTask.Result
                };
            }
            finally
            {
                if (childCreated && !childExited && pi.hProcess != IntPtr.Zero)
                {
                    TerminateProcess(pi.hProcess, 1);
                    WaitForSingleObject(pi.hProcess, 5000);
                }
                SafeClose(ref pi.hThread);
                SafeClose(ref pi.hProcess);
                SafeClose(ref hOutWrite);
                SafeClose(ref hErrWrite);
                SafeClose(ref hNullIn);
                SafeClose(ref hOutRead);
                SafeClose(ref hErrRead);
                SafeClose(ref hJob);
            }
        }

        public static void GenerateDeterministicFile(string path, long totalBytes, ulong seed)
        {
            const int BufSize = 1024 * 1024;
            byte[] buf = new byte[BufSize];
            ulong state = seed;
            long written = 0;

            using (var fs = new FileStream(path, FileMode.Create, FileAccess.Write, FileShare.None, BufSize))
            {
                while (written < totalBytes)
                {
                    int toWrite = (int)Math.Min((long)BufSize, totalBytes - written);
                    int offset = 0;
                    while (offset < toWrite)
                    {
                        state = unchecked(state + 0x9e3779b97f4a7c15UL);
                        ulong z = state;
                        z = unchecked((z ^ (z >> 30)) * 0xbf58476d1ce4e5b9UL);
                        z = unchecked((z ^ (z >> 27)) * 0x94d049bb133111ebUL);
                        z ^= z >> 31;

                        int take = Math.Min(8, toWrite - offset);
                        for (int b = 0; b < take; b++)
                        {
                            buf[offset + b] = (byte)(z & 0xFF);
                            z >>= 8;
                        }
                        offset += take;
                    }
                    fs.Write(buf, 0, toWrite);
                    written += toWrite;
                }
                fs.Flush(true);
            }
        }
    }
}
'@

Add-Type -TypeDefinition $csharp -Language CSharp

New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null
$LogPath = Join-Path $OutputDir 'task10-benchmark.log'

function Write-Log {
    param([string]$Message)
    Add-Content -LiteralPath $LogPath -Value $Message -Encoding utf8
    [Console]::Out.WriteLine($Message)
}

function Remove-OwnedDirRecursive {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,

        [Parameter(Mandatory = $true)]
        [string]$OwnedRoot
    )
    if ([string]::IsNullOrWhiteSpace($Path) -or [string]::IsNullOrWhiteSpace($OwnedRoot)) {
        throw "Refusing recursive cleanup: empty path or owning root."
    }
    $fullRoot = [System.IO.Path]::GetFullPath($OwnedRoot)
    $rootPrefix = $fullRoot.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    $fullTarget = ([System.IO.Path]::GetFullPath($Path)).TrimEnd('\', '/')

    if (-not $fullTarget.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase) -or $fullTarget.Length -le $rootPrefix.Length) {
        throw "Refusing recursive cleanup outside owning root: target='$fullTarget' owned_root='$fullRoot'"
    }
    if (Test-Path -LiteralPath $fullTarget) {
        [System.IO.Directory]::Delete($fullTarget, $true)
    }
}

function Get-DriveAvailableBytes {
    param([string]$Root)
    $driveName = ([System.IO.Path]::GetPathRoot($Root)).Substring(0, 1)
    return [System.IO.DriveInfo]::new($driveName).AvailableFreeSpace
}

function Get-ManifestChunkCount {
    param([string]$ManifestPath)
    $manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
    return [int]$manifest.total_chunks
}

function Get-Median {
    param([double[]]$Values)
    $sorted = @($Values | Sort-Object)
    $n = $sorted.Count
    if ($n -eq 0) { throw "Empty array for median" }
    if ($n % 2 -eq 1) {
        return [double]$sorted[[int](($n - 1) / 2)]
    }
    return ([double]$sorted[$n / 2 - 1] + [double]$sorted[$n / 2]) / 2.0
}

function Save-MatrixSnapshots {
    param(
        [System.Collections.Generic.List[object]]$Results,
        [string]$RawCsvPath,
        [string]$RawJsonPath
    )
    $snapshot = @($Results.ToArray())
    if ($snapshot.Count -eq 0) {
        '[]' | Out-File -FilePath $RawJsonPath -Encoding utf8
        return
    }
    $csvRows = $snapshot | Select-Object `
        RunOrder, CaseName, InputBytes, InputGiB, ChunkMiB, ExpectedChunks, ChunkCount, `
        Repeat, Operation, Succeeded, ExitCode, FailureReason, `
        ElapsedSeconds, ThroughputMiBs, PeakProcessMemoryBytes, PeakProcessMemoryMiB, `
        Executable, ArgumentsJson, WorkingDirectory, Stdout, Stderr, CompletedAtUtc
    $csvRows | Export-Csv -LiteralPath $RawCsvPath -NoTypeInformation -Encoding utf8
    ConvertTo-Json -InputObject $snapshot -Depth 5 | Out-File -FilePath $RawJsonPath -Encoding utf8
}

function Invoke-MatrixLoggedCall {
    param(
        [int]$RunOrder,
        [int]$TotalPlanned,
        [pscustomobject]$Case,
        [int]$Repeat,
        [string]$Operation,
        [string]$Executable,
        [string[]]$Arguments,
        [string]$WorkingDirectory,
        [int64]$TimeoutSeconds,
        [Nullable[int]]$KnownChunkCount,
        [scriptblock]$ValidateSuccess,
        [System.Collections.Generic.List[object]]$Results,
        [string]$RawJsonlPath,
        [string]$RawCsvPath,
        [string]$RawJsonPath
    )

    $payloadMiB = [double]$Case.InputBytes / 1048576.0
    $inputGiB = [Math]::Round($Case.InputBytes / 1073741824.0, 6)
    $argsList = [string[]]@($Arguments)
    $argsJson = ConvertTo-Json -InputObject $argsList -Compress

    $res = $null
    $launchError = ''
    try {
        $res = [ChunkerTask10.JobRunner]::RunWithJob($Executable, $argsList, $WorkingDirectory, $TimeoutSeconds)
    }
    catch {
        $launchError = $_.Exception.Message
    }

    $succeeded = $false
    $failureReason = ''
    $chunkCount = $KnownChunkCount
    $exitCode = if ($null -ne $res) { $res.ExitCode } else { $null }
    $stdout = if ($null -ne $res) { $res.Stdout } else { '' }
    $stderr = if ($null -ne $res) { $res.Stderr } else { '' }
    $elapsed = if ($null -ne $res) { [Math]::Round($res.ElapsedSeconds, 6) } else { $null }
    $peakBytes = if ($null -ne $res) { $res.PeakProcessMemoryBytes } else { $null }
    $peakMiB = if ($null -ne $res) { [Math]::Round($res.PeakProcessMemoryBytes / 1048576.0, 3) } else { $null }

    if (-not [string]::IsNullOrEmpty($launchError)) {
        $failureReason = "$Operation failed in $($Case.CaseName) rep ${Repeat}: $launchError"
    }
    elseif ($exitCode -ne 0) {
        $failureReason = "$Operation failed in $($Case.CaseName) rep $Repeat (exit=$exitCode): $($stderr.TrimEnd())"
    }
    else {
        $succeeded = $true
        if ($null -ne $ValidateSuccess) {
            try {
                $valOut = & $ValidateSuccess $res
                if ($null -ne $valOut) {
                    $chunkCount = [int]$valOut
                }
            }
            catch {
                $succeeded = $false
                $failureReason = $_.Exception.Message
            }
        }
    }

    $throughput = if ($succeeded -and $null -ne $res -and $res.ElapsedSeconds -gt 0) {
        [Math]::Round($payloadMiB / $res.ElapsedSeconds, 3)
    } else {
        $null
    }

    $row = [pscustomobject]@{
        RunOrder               = $RunOrder
        CaseName               = [string]$Case.CaseName
        InputBytes             = [int64]$Case.InputBytes
        InputGiB               = $inputGiB
        ChunkMiB               = [int64]$Case.ChunkMiB
        ExpectedChunks         = [int]$Case.ExpectedChunks
        ChunkCount             = $chunkCount
        Repeat                 = $Repeat
        Operation              = $Operation
        Succeeded              = $succeeded
        ExitCode               = $exitCode
        FailureReason          = $failureReason
        ElapsedSeconds         = $elapsed
        ThroughputMiBs         = $throughput
        PeakProcessMemoryBytes = $peakBytes
        PeakProcessMemoryMiB   = $peakMiB
        Executable             = $Executable
        Arguments              = $argsList
        ArgumentsJson          = $argsJson
        WorkingDirectory       = $WorkingDirectory
        Stdout                 = $stdout
        Stderr                 = $stderr
        CompletedAtUtc         = (Get-Date).ToUniversalTime().ToString('o')
    }

    # Persist each completed/failed matrix call before waiting on any subsequent invocation.
    $Results.Add($row)
    $jsonLine = ConvertTo-Json -InputObject $row -Compress -Depth 5
    $sw = [System.IO.StreamWriter]::new($RawJsonlPath, $true, [System.Text.UTF8Encoding]::new($false))
    try {
        $sw.AutoFlush = $true
        $sw.WriteLine($jsonLine)
        $sw.Flush()
    }
    finally {
        $sw.Dispose()
    }
    Save-MatrixSnapshots -Results $Results -RawCsvPath $RawCsvPath -RawJsonPath $RawJsonPath

    $chunkDisp = if ($null -ne $chunkCount) { [string]$chunkCount } else { 'n/a' }
    $exitDisp = if ($null -ne $exitCode) { [string]$exitCode } else { 'err' }
    $elapsedDisp = if ($null -ne $elapsed) { '{0,8:F3}s' -f $elapsed } else { '     n/a ' }
    $rateDisp = if ($null -ne $throughput) { '{0,8:F2} MiB/s' -f $throughput } else { '     n/a      ' }
    $peakDisp = if ($null -ne $peakBytes) { '{0} B ({1,6:F2} MiB)' -f $peakBytes, $peakMiB } else { 'n/a' }
    Write-Log ("[{0,2}/{1}] {2,-12} rep={3} op={4,-6} ok={5,-5} chunks={6,-4} exit={7} elapsed={8} rate={9} peak={10}" -f `
        $RunOrder, $TotalPlanned, $Case.CaseName, $Repeat, $Operation, $succeeded, $chunkDisp, $exitDisp, $elapsedDisp, $rateDisp, $peakDisp)

    if (-not $succeeded) {
        throw $failureReason
    }
    return $row
}

Write-Log "=== Task 10 Method B Runner Started: $((Get-Date).ToString('o')) ==="
Write-Log "Mode=$Mode BinaryPath=$BinaryPath ScratchRoot=$ScratchRoot OutputDir=$OutputDir TimeoutSeconds=$TimeoutSeconds Repeats=$Repeats"
$binHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $BinaryPath).Hash
$binLen = (Get-Item -LiteralPath $BinaryPath).Length
Write-Log "ReleaseBinary: SizeBytes=$binLen SHA256=$binHash"

if ($Mode -eq 'Smoke' -or $Mode -eq 'All') {
    Write-Log "`n=== SECTION: METHOD B SMOKE TEST (PATH WITH SPACES) ==="
    $smokeDir = Join-Path $ScratchRoot ('chunker task10 smoke ' + [guid]::NewGuid().ToString('N'))
    try {
        $spaceSub = Join-Path $smokeDir 'folder with spaces'
        $bundlesDir = Join-Path $spaceSub 'bundles out'
        New-Item -ItemType Directory -Path $spaceSub -Force | Out-Null
        New-Item -ItemType Directory -Path $bundlesDir -Force | Out-Null

        $smokeSrc = Join-Path $spaceSub 'smoke file.bin'
        $smokeBytes = 2L * 1024L * 1024L
        [ChunkerTask10.JobRunner]::GenerateDeterministicFile($smokeSrc, $smokeBytes, 0xCAFEBABE1001UL)
        $smokeRestore = Join-Path $spaceSub 'restored smoke file.bin'

        $smokeBundle = Join-Path $bundlesDir 'smoke file.bin.chunks'

        $rSplit = [ChunkerTask10.JobRunner]::RunWithJob($BinaryPath, @('split', $smokeSrc, '--output', $bundlesDir, '--chunk-size', '1'), $spaceSub, $TimeoutSeconds)
        Write-Log ("SMOKE split: exit={0} elapsed={1:F4}s peak_bytes={2} peak_mib={3:F2} stdout=`"{4}`" stderr=`"{5}`"" -f $rSplit.ExitCode, $rSplit.ElapsedSeconds, $rSplit.PeakProcessMemoryBytes, ($rSplit.PeakProcessMemoryBytes / 1048576.0), $rSplit.Stdout.TrimEnd(), $rSplit.Stderr.TrimEnd())
        if ($rSplit.ExitCode -ne 0 -or $rSplit.PeakProcessMemoryBytes -eq 0 -or -not $rSplit.Stdout.StartsWith('Created bundle: ') -or -not [string]::IsNullOrEmpty($rSplit.Stderr)) {
            throw "Smoke split failed assertion"
        }

        $rVerify = [ChunkerTask10.JobRunner]::RunWithJob($BinaryPath, @('verify', $smokeBundle), $spaceSub, $TimeoutSeconds)
        Write-Log ("SMOKE verify: exit={0} elapsed={1:F4}s peak_bytes={2} peak_mib={3:F2} stdout=`"{4}`" stderr=`"{5}`"" -f $rVerify.ExitCode, $rVerify.ElapsedSeconds, $rVerify.PeakProcessMemoryBytes, ($rVerify.PeakProcessMemoryBytes / 1048576.0), $rVerify.Stdout.TrimEnd(), $rVerify.Stderr.TrimEnd())
        if ($rVerify.ExitCode -ne 0 -or $rVerify.PeakProcessMemoryBytes -eq 0 -or -not $rVerify.Stdout.StartsWith('Verified bundle: ') -or -not [string]::IsNullOrEmpty($rVerify.Stderr)) {
            throw "Smoke verify failed assertion"
        }

        $rMerge = [ChunkerTask10.JobRunner]::RunWithJob($BinaryPath, @('merge', $smokeBundle, '--output', $smokeRestore), $spaceSub, $TimeoutSeconds)
        Write-Log ("SMOKE merge: exit={0} elapsed={1:F4}s peak_bytes={2} peak_mib={3:F2} stdout=`"{4}`" stderr=`"{5}`"" -f $rMerge.ExitCode, $rMerge.ElapsedSeconds, $rMerge.PeakProcessMemoryBytes, ($rMerge.PeakProcessMemoryBytes / 1048576.0), $rMerge.Stdout.TrimEnd(), $rMerge.Stderr.TrimEnd())
        if ($rMerge.ExitCode -ne 0 -or $rMerge.PeakProcessMemoryBytes -eq 0 -or -not $rMerge.Stdout.StartsWith('Merged file: ') -or -not [string]::IsNullOrEmpty($rMerge.Stderr)) {
            throw "Smoke merge failed assertion"
        }
        $smokeRestoreLen = (Get-Item -LiteralPath $smokeRestore).Length
        if ($smokeRestoreLen -ne $smokeBytes) {
            throw "Smoke restore length mismatch: $smokeRestoreLen != $smokeBytes"
        }

        # Invalid invocation (regular file passed as bundle to merge) -> expect nonzero exit and diagnostic stderr
        $rInvalid = [ChunkerTask10.JobRunner]::RunWithJob($BinaryPath, @('merge', $smokeSrc), $spaceSub, $TimeoutSeconds)
        Write-Log ("SMOKE invalid: exit={0} elapsed={1:F4}s peak_bytes={2} peak_mib={3:F2} stdout=`"{4}`" stderr=`"{5}`"" -f $rInvalid.ExitCode, $rInvalid.ElapsedSeconds, $rInvalid.PeakProcessMemoryBytes, ($rInvalid.PeakProcessMemoryBytes / 1048576.0), $rInvalid.Stdout.TrimEnd(), $rInvalid.Stderr.TrimEnd())
        if ($rInvalid.ExitCode -eq 0 -or -not [string]::IsNullOrEmpty($rInvalid.Stdout) -or -not $rInvalid.Stderr.Contains('Bundle path must be a directory:')) {
            throw "Smoke invalid invocation did not fail with expected diagnostic"
        }
        Write-Log "SMOKE TEST PASSED (valid + invalid invocations verified; invalid run excluded from benchmark matrix)."
    }
    finally {
        Remove-OwnedDirRecursive -Path $smokeDir -OwnedRoot $ScratchRoot
    }
}

if ($Mode -eq 'Matrix' -or $Mode -eq 'All') {
    Write-Log "`n=== SECTION: ENVIRONMENT & FREE DISK CHECK ==="
    $freeBytes = Get-DriveAvailableBytes $ScratchRoot
    $minFreeBytes = [int64]$MinFreeGiB * 1024L * 1024L * 1024L
    $freeGiB = $freeBytes / (1024.0 * 1024.0 * 1024.0)
    Write-Log ("Free space on {0}: {1} bytes ({2:F2} GiB); minimum required: {3} bytes ({4} GiB)" -f $ScratchRoot, $freeBytes, $freeGiB, $minFreeBytes, $MinFreeGiB)
    if ($freeBytes -lt $minFreeBytes) {
        throw ("Insufficient free disk space on {0}: required {1} bytes ({2} GiB), available {3} bytes ({4:F2} GiB)" -f $ScratchRoot, $minFreeBytes, $MinFreeGiB, $freeBytes, $freeGiB)
    }

    $rustcVer = (& rustc --version) -join ' '
    $cargoVer = (& cargo --version) -join ' '
    $osInfo = Get-CimInstance Win32_OperatingSystem
    $driveLetter = ([System.IO.Path]::GetPathRoot($ScratchRoot)).Substring(0, 1)
    $volInfo = Get-Volume -DriveLetter $driveLetter
    $diskInfo = Get-Partition -DriveLetter $driveLetter | Get-Disk | Select-Object -First 1
    Write-Log "OS: $($osInfo.Caption) | Version=$($osInfo.Version) | Build=$($osInfo.BuildNumber) | Arch=$($osInfo.OSArchitecture)"
    Write-Log "Toolchain: $rustcVer | $cargoVer"
    Write-Log "Storage: Disk='$($diskInfo.FriendlyName)' BusType=$($diskInfo.BusType) Volume=${driveLetter}: FS=$($volInfo.FileSystem) ClusterBytes=$($volInfo.AllocationUnitSize) Label='$($volInfo.FileSystemLabel)'"

    $benchRoot = [System.IO.Path]::GetFullPath((Join-Path $ScratchRoot ('chunker_task10_bench_' + [guid]::NewGuid().ToString('N'))))
    New-Item -ItemType Directory -Path $benchRoot -Force | Out-Null

    $matrixCases = if ($null -ne $Cases -and @($Cases).Count -gt 0) {
        @($Cases | ForEach-Object {
            [pscustomobject]@{
                CaseName       = [string]$_.CaseName
                InputBytes     = [int64]$_.InputBytes
                ChunkMiB       = [int64]$_.ChunkMiB
                ExpectedChunks = [int]$_.ExpectedChunks
            }
        })
    } else {
        @(
            [pscustomobject]@{ CaseName = '1GiB_500MiB';  InputBytes = 1L * 1024L * 1024L * 1024L;  ChunkMiB = 500L; ExpectedChunks = 3 },
            [pscustomobject]@{ CaseName = '4GiB_500MiB';  InputBytes = 4L * 1024L * 1024L * 1024L;  ChunkMiB = 500L; ExpectedChunks = 9 },
            [pscustomobject]@{ CaseName = '4GiB_16MiB';   InputBytes = 4L * 1024L * 1024L * 1024L;  ChunkMiB = 16L;  ExpectedChunks = 256 },
            [pscustomobject]@{ CaseName = '4GiB_1MiB';    InputBytes = 4L * 1024L * 1024L * 1024L;  ChunkMiB = 1L;   ExpectedChunks = 4096 },
            [pscustomobject]@{ CaseName = '10GiB_500MiB'; InputBytes = 10L * 1024L * 1024L * 1024L; ChunkMiB = 500L; ExpectedChunks = 21 }
        )
    }

    $totalPlanned = @($matrixCases).Count * $Repeats * 3
    $rawJsonl = Join-Path $OutputDir 'raw_runs.jsonl'
    $rawCsv = Join-Path $OutputDir 'raw_runs.csv'
    $rawJson = Join-Path $OutputDir 'raw_runs.json'
    $summaryCsv = Join-Path $OutputDir 'summary.csv'

    $results = New-Object System.Collections.Generic.List[object]
    $seq = 0
    $caseIdx = 0
    $currentSourceSize = -1L
    $currentSourceDir = ''
    $currentSourceFile = ''
    $currentSizeTag = ''

    try {
        foreach ($c in $matrixCases) {
            $caseIdx++
            if ($c.InputBytes -ne $currentSourceSize) {
                if ($currentSourceDir -and (Test-Path -LiteralPath $currentSourceDir)) {
                    Remove-OwnedDirRecursive -Path $currentSourceDir -OwnedRoot $benchRoot
                }
                $currentSizeTag = if ($c.InputBytes % 1073741824L -eq 0) {
                    "{0}GiB" -f ($c.InputBytes / 1073741824L)
                } else {
                    "{0}B" -f $c.InputBytes
                }
                $currentSourceDir = Join-Path $benchRoot ("src_{0}" -f $currentSizeTag)
                New-Item -ItemType Directory -Path $currentSourceDir -Force | Out-Null
                $currentSourceFile = Join-Path $currentSourceDir ("payload_{0}.bin" -f $currentSizeTag)
                $seed = if ($c.InputBytes % 1073741824L -eq 0) {
                    [uint64](0x5A17000000000000UL + [uint64]($c.InputBytes / 1073741824L))
                } else {
                    [uint64](0x5A17000000000000UL + [uint64]$c.InputBytes)
                }
                Write-Log ("`nGenerating shared {0} ({1} B, seed=0x{2:X16}) deterministic source at {3}..." -f $currentSizeTag, $c.InputBytes, $seed, $currentSourceFile)
                [ChunkerTask10.JobRunner]::GenerateDeterministicFile($currentSourceFile, $c.InputBytes, $seed)
                $currentSourceSize = $c.InputBytes
            }

            for ($rep = 1; $rep -le $Repeats; $rep++) {
                # Generate repeat directory name independently of CaseName so labels never escape $benchRoot.
                $repDir = Join-Path $benchRoot ("case{0:D3}_rep{1:D2}_{2}" -f $caseIdx, $rep, [guid]::NewGuid().ToString('N').Substring(0, 8))
                $bundleParent = Join-Path $repDir 'bundle_parent'
                $restorePath = Join-Path $repDir 'restored.bin'
                New-Item -ItemType Directory -Path $bundleParent -Force | Out-Null
                $expectedBundleDir = Join-Path $bundleParent ("payload_{0}.bin.chunks" -f $currentSizeTag)

                try {
                    # 1. split
                    $seq++
                    $splitArgs = @('split', $currentSourceFile, '--output', $bundleParent, '--chunk-size', [string]$c.ChunkMiB)
                    $splitValidate = {
                        param($res)
                        if ($res.Stdout.Contains('Reused chunks:')) {
                            throw "Unexpected chunk reuse detected in $($c.CaseName) rep $rep"
                        }
                        $count = Get-ManifestChunkCount (Join-Path $expectedBundleDir 'manifest.json')
                        if ($count -ne $c.ExpectedChunks) {
                            throw "Unexpected chunk count in $($c.CaseName) rep ${rep}: got $count expected $($c.ExpectedChunks)"
                        }
                        return $count
                    }
                    $splitRow = Invoke-MatrixLoggedCall `
                        -RunOrder $seq -TotalPlanned $totalPlanned -Case $c -Repeat $rep -Operation 'split' `
                        -Executable $BinaryPath -Arguments $splitArgs -WorkingDirectory $repDir `
                        -TimeoutSeconds $TimeoutSeconds -KnownChunkCount $null -ValidateSuccess $splitValidate `
                        -Results $results -RawJsonlPath $rawJsonl -RawCsvPath $rawCsv -RawJsonPath $rawJson
                    $chunkCount = [int]$splitRow.ChunkCount

                    # 2. verify
                    $seq++
                    $verifyArgs = @('verify', $expectedBundleDir)
                    Invoke-MatrixLoggedCall `
                        -RunOrder $seq -TotalPlanned $totalPlanned -Case $c -Repeat $rep -Operation 'verify' `
                        -Executable $BinaryPath -Arguments $verifyArgs -WorkingDirectory $repDir `
                        -TimeoutSeconds $TimeoutSeconds -KnownChunkCount $chunkCount -ValidateSuccess $null `
                        -Results $results -RawJsonlPath $rawJsonl -RawCsvPath $rawCsv -RawJsonPath $rawJson | Out-Null

                    # 3. merge
                    $seq++
                    $mergeArgs = @('merge', $expectedBundleDir, '--output', $restorePath)
                    $mergeValidate = {
                        param($res)
                        $restoredLen = (Get-Item -LiteralPath $restorePath).Length
                        if ($restoredLen -ne $c.InputBytes) {
                            throw "Restored length mismatch in $($c.CaseName) rep ${rep}: $restoredLen != $($c.InputBytes)"
                        }
                        return $chunkCount
                    }
                    Invoke-MatrixLoggedCall `
                        -RunOrder $seq -TotalPlanned $totalPlanned -Case $c -Repeat $rep -Operation 'merge' `
                        -Executable $BinaryPath -Arguments $mergeArgs -WorkingDirectory $repDir `
                        -TimeoutSeconds $TimeoutSeconds -KnownChunkCount $chunkCount -ValidateSuccess $mergeValidate `
                        -Results $results -RawJsonlPath $rawJsonl -RawCsvPath $rawCsv -RawJsonPath $rawJson | Out-Null
                }
                finally {
                    Remove-OwnedDirRecursive -Path $repDir -OwnedRoot $benchRoot
                }
            }
        }
    }
    finally {
        Remove-OwnedDirRecursive -Path $benchRoot -OwnedRoot $ScratchRoot

        $succeededRows = @($results | Where-Object { $_.Succeeded -eq $true })
        $failedCount = @($results | Where-Object { $_.Succeeded -ne $true }).Count
        Write-Log ("`n=== SECTION: MEDIAN AND RANGE SUMMARY ({0} SUCCEEDED, {1} FAILED/EXCLUDED) ===" -f $succeededRows.Count, $failedCount)
        $summaryRows = New-Object System.Collections.Generic.List[object]
        foreach ($c in $matrixCases) {
            foreach ($op in @('split', 'verify', 'merge')) {
                $grp = @($succeededRows | Where-Object { $_.CaseName -eq $c.CaseName -and $_.Operation -eq $op })
                if ($grp.Count -eq 0) {
                    continue
                }
                $el = [double[]]@($grp | ForEach-Object { [double]$_.ElapsedSeconds })
                $tp = [double[]]@($grp | ForEach-Object { [double]$_.ThroughputMiBs })
                $pk = [double[]]@($grp | ForEach-Object { [double]$_.PeakProcessMemoryMiB })
                $pkB = [double[]]@($grp | ForEach-Object { [double]$_.PeakProcessMemoryBytes })

                $elMed = Get-Median $el
                $elMin = ($el | Measure-Object -Minimum).Minimum
                $elMax = ($el | Measure-Object -Maximum).Maximum
                $tpMed = Get-Median $tp
                $tpMin = ($tp | Measure-Object -Minimum).Minimum
                $tpMax = ($tp | Measure-Object -Maximum).Maximum
                $pkMed = Get-Median $pk
                $pkMin = ($pk | Measure-Object -Minimum).Minimum
                $pkMax = ($pk | Measure-Object -Maximum).Maximum
                $pkBMed = Get-Median $pkB

                $sRow = [pscustomobject]@{
                    Case                 = $c.CaseName
                    Chunks               = $c.ExpectedChunks
                    Operation            = $op
                    SuccessfulRuns       = $grp.Count
                    ElapsedMedianS       = [Math]::Round($elMed, 3, [MidpointRounding]::AwayFromZero)
                    ElapsedRangeS        = ("{0:F3}..{1:F3}" -f $elMin, $elMax)
                    ThroughputMedianMiBs = [Math]::Round($tpMed, 2, [MidpointRounding]::AwayFromZero)
                    ThroughputRangeMiBs  = ("{0:F2}..{1:F2}" -f $tpMin, $tpMax)
                    PeakMedianMiB        = [Math]::Round($pkMed, 2, [MidpointRounding]::AwayFromZero)
                    PeakRangeMiB         = ("{0:F2}..{1:F2}" -f $pkMin, $pkMax)
                    PeakMedianBytes      = [int64]$pkBMed
                }
                $summaryRows.Add($sRow)
                Write-Log ("{0,-12} chunks={1,-4} {2,-6} n={3} | elapsed med={4,7:F3}s ({5}) | rate med={6,7:F2} MiB/s ({7}) | peak med={8,6:F2} MiB ({9})" -f $sRow.Case, $sRow.Chunks, $sRow.Operation, $sRow.SuccessfulRuns, $sRow.ElapsedMedianS, $sRow.ElapsedRangeS, $sRow.ThroughputMedianMiBs, $sRow.ThroughputRangeMiBs, $sRow.PeakMedianMiB, $sRow.PeakRangeMiB)
            }
        }

        if ($summaryRows.Count -gt 0) {
            $summaryRows | Export-Csv -LiteralPath $summaryCsv -NoTypeInformation -Encoding utf8
            Write-Log ("Summary CSV: {0} (SHA256={1})" -f $summaryCsv, (Get-FileHash -Algorithm SHA256 -LiteralPath $summaryCsv).Hash)
        }
        else {
            Write-Log "Summary CSV: omitted (0 successful runs)."
        }
        if (Test-Path -LiteralPath $rawJsonl) {
            Write-Log ("Raw JSONL: {0} (SHA256={1})" -f $rawJsonl, (Get-FileHash -Algorithm SHA256 -LiteralPath $rawJsonl).Hash)
        }
        if (Test-Path -LiteralPath $rawCsv) {
            Write-Log ("Raw CSV: {0} (SHA256={1})" -f $rawCsv, (Get-FileHash -Algorithm SHA256 -LiteralPath $rawCsv).Hash)
        }
        if (Test-Path -LiteralPath $rawJson) {
            Write-Log ("Raw JSON: {0} (SHA256={1})" -f $rawJson, (Get-FileHash -Algorithm SHA256 -LiteralPath $rawJson).Hash)
        }
    }
}

Write-Log ("`nLog file: {0}" -f $LogPath)
