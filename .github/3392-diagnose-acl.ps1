param([switch]$DisableRestore)
$ErrorActionPreference = 'Stop'
Add-Type @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class AclEvidence {
    [StructLayout(LayoutKind.Sequential)]
    struct UnicodeString { public ushort Length, MaximumLength; public IntPtr Buffer; }
    [StructLayout(LayoutKind.Sequential)]
    struct Attributes {
        public uint Length;
        public IntPtr RootDirectory, Name;
        public uint Flags;
        public IntPtr SecurityDescriptor, QualityOfService;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct IoStatus { public IntPtr Status, Information; }
    [DllImport("ntdll.dll")]
    static extern int NtOpenFile(out IntPtr handle, uint access, ref Attributes attributes,
        out IoStatus status, uint share, uint options);
    [DllImport("ntdll.dll")]
    static extern uint RtlNtStatusToDosError(int status);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool ConvertStringSecurityDescriptorToSecurityDescriptor(string text,
        uint revision, out IntPtr descriptor, IntPtr size);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool GetSecurityDescriptorDacl(IntPtr descriptor, out int present,
        out IntPtr dacl, out int defaulted);
    [DllImport("advapi32.dll")]
    static extern uint SetSecurityInfo(SafeFileHandle file, uint type, uint flags, IntPtr owner,
        IntPtr group, IntPtr dacl, IntPtr sacl);
    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool MoveFileEx(string source, string target, uint flags);
    [StructLayout(LayoutKind.Sequential)]
    struct Luid { public uint Low; public int High; }
    [StructLayout(LayoutKind.Sequential)]
    struct Privilege { public uint Count; public Luid Id; public uint Attributes; }
    [DllImport("kernel32.dll")]
    static extern IntPtr GetCurrentProcess();
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool OpenProcessToken(IntPtr process,uint access,out SafeFileHandle token);
    [DllImport("advapi32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
    static extern bool LookupPrivilegeValue(string system,string name,out Luid id);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool AdjustTokenPrivileges(SafeFileHandle token,bool disableAll,ref Privilege change,int size,IntPtr previous,IntPtr result);
    public static int DisableRestore() {
        SafeFileHandle token;
        if (!OpenProcessToken(GetCurrentProcess(),0x0028,out token)) throw new Win32Exception();
        using (token) {
            Luid id;
            if (!LookupPrivilegeValue(null,"SeRestorePrivilege",out id)) throw new Win32Exception();
            var request = new Privilege { Count=1,Id=id,Attributes=0 };
            if (!AdjustTokenPrivileges(token,false,ref request,0,IntPtr.Zero,IntPtr.Zero)) throw new Win32Exception();
            return Marshal.GetLastWin32Error();
        }
    }

    static SafeFileHandle Open(string fullPath, uint access, uint options) {
        string nativeName = @"\??\" + fullPath;
        IntPtr chars = Marshal.StringToHGlobalUni(nativeName);
        IntPtr name = Marshal.AllocHGlobal(Marshal.SizeOf<UnicodeString>());
        try {
            Marshal.StructureToPtr(new UnicodeString {
                Length=(ushort)(nativeName.Length * 2), MaximumLength=(ushort)(nativeName.Length * 2 + 2), Buffer=chars
            },name,false);
            var attributes = new Attributes { Length=(uint)Marshal.SizeOf<Attributes>(),Name=name,Flags=0x40 };
            IntPtr raw; IoStatus io;
            int status = NtOpenFile(out raw, access, ref attributes, out io, 7, 0x00200001 | options);
            if (status < 0) throw new Win32Exception((int)RtlNtStatusToDosError(status));
            return new SafeFileHandle(raw,true);
        } finally { Marshal.FreeHGlobal(name); Marshal.FreeHGlobal(chars); }
    }
    public static int TestOpen(string fullPath, uint access, uint options) {
        try { using (Open(fullPath,access,options)) {} return 0; }
        catch (Win32Exception error) { return error.NativeErrorCode; }
    }
    public static int Move(string origin,string target) {
        if (MoveFileEx(@"\\?\" + origin,@"\\?\" + target,8)) return 0;
        return Marshal.GetLastWin32Error();
    }
    public static void Set(string path, string daclText) {
        using (var handle = Open(path, 0x00060000, 0)) {
            IntPtr descriptor;
            if (!ConvertStringSecurityDescriptorToSecurityDescriptor(daclText,1,out descriptor,IntPtr.Zero))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            try {
                int present, defaulted; IntPtr dacl;
                if (!GetSecurityDescriptorDacl(descriptor,out present,out dacl,out defaulted) || present == 0)
                    throw new Win32Exception(Marshal.GetLastWin32Error());
                uint changed = SetSecurityInfo(handle,1,0x80000004,IntPtr.Zero,IntPtr.Zero,dacl,IntPtr.Zero);
                if (changed != 0) throw new Win32Exception((int)changed);
            } finally { LocalFree(descriptor); }
        }
    }
}
'@

$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent()
$sid = $identity.User.Value
if ($DisableRestore) { "DisableRestore=$([AclEvidence]::DisableRestore())" }
& (Join-Path $env:SystemRoot 'System32/whoami.exe') /priv
"Windows=$([Environment]::OSVersion.Version), DefaultOwnerIsUser=$($identity.Owner.Value -eq $sid), TEMP=$env:TEMP"
$root = Join-Path ([IO.Path]::GetTempPath()).TrimEnd('\') ("probe-3392-" + [Guid]::NewGuid().ToString('N'))
$provider = Join-Path $root 'provider'
$source = Join-Path $provider 'origin'
$dest = Join-Path $provider 'moved'
$full = "D:P(A;;FA;;;$sid)"
[IO.Directory]::CreateDirectory($provider) | Out-Null
$cases = @(
    @{name='old ACL'; parent=''; deny='00100000'; allow='00060102'},
    @{name='parent deny'; parent="(D;;0x00000040;;;$sid)"; deny='00100000'; allow='00060102'},
    @{name='two explicit denies'; parent="(D;;0x00000040;;;$sid)"; deny='00110000'; allow='00060102'},
    @{name='everyone parent deny'; parent='(D;;0x00000040;;;WD)'; deny='00110000'; allow='00060102'},
    @{name='no source add-file'; parent="(D;;0x00000040;;;$sid)"; deny='00110000'; allow='00060100'},
    @{name='no source data access'; parent="(D;;0x00000040;;;$sid)"; deny='00110000'; allow='00060000'},
    @{name='deny destination creation'; parent="(D;;0x00000044;;;$sid)"; deny='00110000'; allow='00060102'}
)
foreach ($case in $cases) {
    [AclEvidence]::Set($provider,$full)
    [IO.Directory]::CreateDirectory($source) | Out-Null
    [AclEvidence]::Set($provider,"D:P$($case.parent)(A;;FA;;;$sid)")
    [AclEvidence]::Set($source,"D:P(D;;0x$($case.deny);;;$sid)(A;;0x$($case.allow);;;$sid)")
    $plain = [AclEvidence]::TestOpen($source, 0x00010000, 0)
    $backup = [AclEvidence]::TestOpen($source, 0x00010000, 0x4000)
    $parentDelete = [AclEvidence]::TestOpen($provider, 0x40, 0)
    $move = [AclEvidence]::Move($source,$dest)
    [pscustomobject]@{case=$case.name; directDelete=$plain; backupDelete=$backup; parentDelete=$parentDelete; move=$move} | ConvertTo-Json -Compress
    $child = if ($move -eq 0) { $dest } else { $source }
    [AclEvidence]::Set($child,$full)
    [IO.Directory]::Delete($child)
}
[AclEvidence]::Set($provider,$full)
[IO.Directory]::Delete($provider)
[IO.Directory]::Delete($root)
