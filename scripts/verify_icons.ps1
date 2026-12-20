#requires -Version 7.0
[CmdletBinding(DefaultParameterSetName = 'Executable')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Executable')]
    [string]$Executable,
    [Parameter(Mandatory, ParameterSetName = 'Build')]
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$repo = Join-Path $PSScriptRoot '..'
if ($Build) {
    Push-Location -LiteralPath $repo
    try {
        $artifact = @(cargo build --release --locked --bin pixstride --message-format=json-render-diagnostics |
            ForEach-Object {
                $event = ConvertFrom-Json -InputObject $_ -AsHashtable
                if ($event.reason -eq 'compiler-artifact' -and $event.target.name -eq 'pixstride' -and
                    $event.target.kind -contains 'bin' -and $event.executable) {
                    $event.executable
                }
            })
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        if ($artifact.Count -ne 1) { throw 'Expected one Pixstride executable from Cargo.' }
        $Executable = $artifact[0]
    } finally {
        Pop-Location
    }
}

# Map the resource section without running the executable or loading its imports.
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;

public static class PixstrideIconResources
{
    private delegate bool ResourceNameCallback(IntPtr module, IntPtr type, IntPtr name, IntPtr data);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr LoadLibraryEx(string path, IntPtr file, uint flags);
    [DllImport("kernel32.dll")]
    private static extern bool FreeLibrary(IntPtr module);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern bool EnumResourceNames(IntPtr module, IntPtr type, ResourceNameCallback callback, IntPtr data);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindResource(IntPtr module, IntPtr name, IntPtr type);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LoadResource(IntPtr module, IntPtr resource);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LockResource(IntPtr resource);
    [DllImport("kernel32.dll")]
    private static extern uint SizeofResource(IntPtr module, IntPtr resource);

    private const int Icon = 3;
    private const int GroupIcon = 14;

    private static void Require(bool condition, string message)
    {
        if (!condition) throw new InvalidDataException(message);
    }

    private static byte[] ReadResource(IntPtr module, int type, int id)
    {
        var resource = FindResource(module, (IntPtr)id, (IntPtr)type);
        Require(resource != IntPtr.Zero, $"Missing resource type {type}, ID {id}.");
        var image = LoadResource(module, resource);
        Require(image != IntPtr.Zero, $"Cannot load resource type {type}, ID {id}.");
        var data = LockResource(image);
        uint size = SizeofResource(module, resource);
        Require(data != IntPtr.Zero && size > 0, $"Empty resource type {type}, ID {id}.");
        var bytes = new byte[checked((int)size)];
        Marshal.Copy(data, bytes, 0, bytes.Length);
        return bytes;
    }

    private static void VerifyGroup(IntPtr module, int id, string source)
    {
        byte[] ico = File.ReadAllBytes(source);
        byte[] group = ReadResource(module, GroupIcon, id);
        Require(ico.Length >= 6 && BitConverter.ToUInt16(ico, 0) == 0 &&
            BitConverter.ToUInt16(ico, 2) == 1, $"Invalid ICO header in {source}.");
        int count = BitConverter.ToUInt16(ico, 4);
        var sizes = new HashSet<int> { 16, 20, 24, 28, 32, 40, 48, 56, 64, 128, 256 };
        Require(count == sizes.Count && ico.Length >= 6 + count * 16 &&
            group.Length == 6 + count * 14 && ico.Take(6).SequenceEqual(group.Take(6)),
            $"Invalid icon directory for group {id}.");

        for (int i = 0; i < count; i++)
        {
            int icoEntry = 6 + i * 16;
            int groupEntry = 6 + i * 14;
            uint size = BitConverter.ToUInt32(ico, icoEntry + 8);
            uint offset = BitConverter.ToUInt32(ico, icoEntry + 12);
            Require(size > 0 && offset >= 6 + count * 16 && (ulong)offset + size <= (ulong)ico.Length,
                $"Invalid ICO frame {i} in group {id}.");
            Require(ico.AsSpan(icoEntry, 12).SequenceEqual(group.AsSpan(groupEntry, 12)),
                $"Icon group {id}, frame {i}: directory entry differs from {source}.");
            int side = ico[icoEntry] == 0 ? 256 : ico[icoEntry];
            Require(ico[icoEntry] == ico[icoEntry + 1] && sizes.Remove(side),
                $"Icon group {id}: unexpected or duplicate size at frame {i}.");
            int resourceId = BitConverter.ToUInt16(group, groupEntry + 12);
            byte[] frame = ReadResource(module, Icon, resourceId);
            // The generator writes PNG frames. Check the actual dimensions as well as the directory.
            Require(frame.Length >= 33 && BitConverter.ToString(frame, 0, 16) ==
                "89-50-4E-47-0D-0A-1A-0A-00-00-00-0D-49-48-44-52" &&
                System.Buffers.Binary.BinaryPrimitives.ReadUInt32BigEndian(frame.AsSpan(16)) == side &&
                System.Buffers.Binary.BinaryPrimitives.ReadUInt32BigEndian(frame.AsSpan(20)) == side,
                $"Icon group {id}: expected a {side}x{side} PNG at frame {i}.");
            Require(ico.AsSpan((int)offset, (int)size).SequenceEqual(frame),
                $"Icon group {id}, frame {i}: resource bytes differ from {source}.");
        }
        Console.WriteLine($"Icon group {id}: {Path.GetFileName(source)}, {count} frame(s) verified.");
    }

    public static void Verify(string executable, string iconDirectory, string[] filenames)
    {
        const uint LoadLibraryAsDatafile = 0x00000002;
        var module = LoadLibraryEx(executable, IntPtr.Zero, LoadLibraryAsDatafile);
        if (module == IntPtr.Zero)
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());

        try
        {
            const int Version = 16; // RT_VERSION
            ReadResource(module, Version, 1);
            var ids = new List<long>();
            bool found = EnumResourceNames(module, (IntPtr)GroupIcon, (_, _, name, _) =>
            {
                long value = name.ToInt64();
                ids.Add(value >= 0 && value <= ushort.MaxValue ? value : -1);
                return true;
            }, IntPtr.Zero);
            Require(found && ids.Count > 0 && ids[0] == 101,
                "The first icon group must be the Pixstride application icon (101).");
            Require(ids.Count == filenames.Length, $"Unexpected icon group count: {ids.Count}.");
            for (int i = 0; i < filenames.Length; i++)
                VerifyGroup(module, 101 + i, Path.Combine(iconDirectory, filenames[i]));
        }
        finally
        {
            FreeLibrary(module);
        }
    }
}
'@

$binary = (Resolve-Path -LiteralPath $Executable).Path
$reader = [System.Reflection.PortableExecutable.PEReader]::new([IO.File]::OpenRead($binary))
try {
    $subsystem = $reader.PEHeaders.PEHeader.Subsystem
    if ($subsystem -ne [System.Reflection.PortableExecutable.Subsystem]::WindowsGui) {
        throw "Expected WindowsGui (2), found $subsystem ($([int]$subsystem))."
    }
    Write-Output "PE Subsystem: $subsystem ($([int]$subsystem))"
} finally {
    $reader.Dispose()
}

$icons = Join-Path $repo 'assets/icons'
[PixstrideIconResources]::Verify($binary, $icons, @(
    'pixstride.ico', 'image.ico', 'jpeg.ico', 'png.ico', 'gif.ico',
    'webp.ico', 'bmp.ico', 'tiff.ico', 'apng.ico'
))

$metadata = cargo metadata --format-version 1 --no-deps --locked --manifest-path (Join-Path $repo 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { throw 'Could not read the Cargo package version.' }
$package = ($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'pixstride'
$info = [Diagnostics.FileVersionInfo]::GetVersionInfo($binary)
$expectedFixed = ($package.version -split '[-+]', 2)[0] + '.0'
$fileFixed = "$($info.FileMajorPart).$($info.FileMinorPart).$($info.FileBuildPart).$($info.FilePrivatePart)"
$productFixed = "$($info.ProductMajorPart).$($info.ProductMinorPart).$($info.ProductBuildPart).$($info.ProductPrivatePart)"
if ($fileFixed -ne $expectedFixed -or $productFixed -ne $expectedFixed -or
    $info.FileVersion -cne $package.version -or $info.ProductVersion -cne $package.version -or
    $info.ProductName -cne 'Pixstride' -or $info.FileDescription -cne 'Pixstride' -or
    $info.OriginalFilename -cne 'pixstride.exe' -or $info.Comments -cne $package.license -or
    $info.LegalCopyright -cne 'Copyright (c) 2026 pachi-qwq') {
    throw "Unexpected version resource in $binary (expected $($package.version), file $($info.FileVersion), product $($info.ProductVersion))."
}
Write-Output "RT_VERSION 1: FileVersion=$($info.FileVersion) ProductVersion=$($info.ProductVersion)"
