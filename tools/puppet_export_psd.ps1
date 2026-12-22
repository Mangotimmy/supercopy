<#
.SYNOPSIS
  Unpacks assets/puppets.scpak into editable PNG layer folders + rig.json + multi-layer Adobe .PSD
  files ready for Live2D Cubism Editor / Photoshop / Krita, and optionally repacks edited folders
  back into assets/puppets.scpak.

.EXAMPLE
  .\tools\puppet_export_psd.ps1                 # Export all 5 characters to assets\live2d_export\
  .\tools\puppet_export_psd.ps1 -Repack         # Repack edited assets\live2d_export\ into assets\puppets.scpak
#>
param(
    [switch]$Repack,
    [string]$PackPath = (Join-Path $PSScriptRoot '..\assets\puppets.scpak'),
    [string]$ExportDir = (Join-Path $PSScriptRoot '..\assets\live2d_export')
)

$ErrorActionPreference = 'Stop'

$cs = @"
using System;
using System.IO;
using System.Text;
using System.Drawing;
using System.Drawing.Imaging;
using System.Drawing.Drawing2D;
using System.Runtime.InteropServices;
using System.Collections.Generic;
using System.Globalization;

public static class PuppetPsdTool
{
    private static readonly string[] CharNames = { "original", "sakura", "aqua", "violet", "ember" };
    private static readonly string[] FileNames = {
        "00_bg.jpg", "01_hair_back.png", "02_body.png", "03_head.png",
        "04_eyes_open.png", "05_eyes_closed.png", "06_mouth_idle.png",
        "07_mouth_active.png", "08_hair_front.png"
    };
    private static readonly string[] PsdLayerNames = {
        "Backdrop", "HairBack", "Body", "Head",
        "EyesOpen", "EyesClosed", "MouthIdle", "MouthActive", "HairFront"
    };

    private static void WriteBE16(BinaryWriter bw, short v)
    {
        bw.Write((byte)((v >> 8) & 0xFF));
        bw.Write((byte)(v & 0xFF));
    }
    private static void WriteBEU16(BinaryWriter bw, ushort v)
    {
        bw.Write((byte)((v >> 8) & 0xFF));
        bw.Write((byte)(v & 0xFF));
    }
    private static void WriteBE32(BinaryWriter bw, int v)
    {
        bw.Write((byte)((v >> 24) & 0xFF));
        bw.Write((byte)((v >> 16) & 0xFF));
        bw.Write((byte)((v >> 8) & 0xFF));
        bw.Write((byte)(v & 0xFF));
    }
    private static void WriteBEU32(BinaryWriter bw, uint v)
    {
        bw.Write((byte)((v >> 24) & 0xFF));
        bw.Write((byte)((v >> 16) & 0xFF));
        bw.Write((byte)((v >> 8) & 0xFF));
        bw.Write((byte)(v & 0xFF));
    }

    private static byte[] LoadRgbaCanvas(byte[] imgBytes, int canvasW, int canvasH, bool coverFit)
    {
        using (var ms = new MemoryStream(imgBytes))
        using (var src = new Bitmap(ms))
        using (var dst = new Bitmap(canvasW, canvasH, PixelFormat.Format32bppArgb))
        {
            using (var g = Graphics.FromImage(dst))
            {
                g.Clear(Color.Transparent);
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.SmoothingMode = SmoothingMode.HighQuality;
                if (coverFit)
                {
                    float scale = Math.Max((float)canvasW / src.Width, (float)canvasH / src.Height);
                    float dw = src.Width * scale;
                    float dh = src.Height * scale;
                    g.DrawImage(src, (canvasW - dw) * 0.5f, (canvasH - dh) * 0.5f, dw, dh);
                }
                else
                {
                    g.DrawImage(src, 0, 0, canvasW, canvasH);
                }
            }
            var rect = new Rectangle(0, 0, canvasW, canvasH);
            var data = dst.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
            byte[] buf = new byte[canvasW * canvasH * 4];
            Marshal.Copy(data.Scan0, buf, 0, buf.Length);
            dst.UnlockBits(data);
            return buf; // BGRA order
        }
    }

    // Standard Adobe Photoshop PSD v1 writer (8-bit RGBA, 9 named layers ready for Live2D Cubism Editor)
    private static void WriteLayeredPsd(string psdPath, int w, int h, List<Tuple<string, byte[]>> layers)
    {
        int pxCount = w * h;
        // Precompute merged composite (RGBA planar) for PSD Image Data section
        byte[] compR = new byte[pxCount];
        byte[] compG = new byte[pxCount];
        byte[] compB = new byte[pxCount];
        byte[] compA = new byte[pxCount];
        for (int i = 0; i < pxCount; i++) { compA[i] = 255; }

        foreach (var layer in layers)
        {
            byte[] bgra = layer.Item2;
            for (int i = 0; i < pxCount; i++)
            {
                float a = bgra[i * 4 + 3] / 255f;
                if (a <= 0f) continue;
                float inv = 1f - a;
                compB[i] = (byte)Math.Min(255, Math.Round(bgra[i * 4 + 0] * a + compB[i] * inv));
                compG[i] = (byte)Math.Min(255, Math.Round(bgra[i * 4 + 1] * a + compG[i] * inv));
                compR[i] = (byte)Math.Min(255, Math.Round(bgra[i * 4 + 2] * a + compR[i] * inv));
            }
        }

        // Build Layer Info section in memory so we can write exact big-endian lengths
        byte[] layerInfoBytes;
        using (var lms = new MemoryStream())
        using (var lbw = new BinaryWriter(lms))
        {
            WriteBE16(lbw, (short)layers.Count);
            int channelDataLen = 2 + pxCount; // compression(2) + raw bytes
            short[] chIds = { -1, 0, 1, 2 }; // Alpha, R, G, B

            foreach (var layer in layers)
            {
                string name = layer.Item1;
                byte[] nameAscii = Encoding.ASCII.GetBytes(name);
                // Layer rect: top, left, bottom, right
                WriteBE32(lbw, 0);
                WriteBE32(lbw, 0);
                WriteBE32(lbw, h);
                WriteBE32(lbw, w);
                // Number of channels = 4 (A, R, G, B)
                WriteBEU16(lbw, 4);
                foreach (short cid in chIds)
                {
                    WriteBE16(lbw, cid);
                    WriteBE32(lbw, channelDataLen);
                }
                lbw.Write(Encoding.ASCII.GetBytes("8BIM"));
                lbw.Write(Encoding.ASCII.GetBytes("norm"));
                lbw.Write((byte)255); // opacity
                lbw.Write((byte)0);   // clipping
                lbw.Write((byte)0);   // flags (visible)
                lbw.Write((byte)0);   // filler

                // Extra data: mask(4)=0 + blending ranges(4)=0 + Pascal string padded to multiple of 4
                int pascalLen = 1 + nameAscii.Length;
                int pad = (4 - (pascalLen % 4)) % 4;
                int extraLen = 4 + 4 + pascalLen + pad;
                WriteBE32(lbw, extraLen);
                WriteBE32(lbw, 0); // layer mask data length
                WriteBE32(lbw, 0); // layer blending ranges length
                lbw.Write((byte)nameAscii.Length);
                lbw.Write(nameAscii);
                for (int p = 0; p < pad; p++) lbw.Write((byte)0);
            }

            // Channel image data for each layer (A, R, G, B; raw compression = 0)
            byte[] plane = new byte[pxCount];
            foreach (var layer in layers)
            {
                byte[] bgra = layer.Item2;
                int[] offsets = { 3, 2, 1, 0 }; // A, R, G, B in BGRA
                foreach (int chOff in offsets)
                {
                    WriteBEU16(lbw, 0); // Raw (uncompressed) for universal Live2D Cubism / PSD compatibility
                    for (int i = 0; i < pxCount; i++) plane[i] = bgra[i * 4 + chOff];
                    lbw.Write(plane);
                }
            }
            if ((lms.Length & 1) != 0) lbw.Write((byte)0);
            layerInfoBytes = lms.ToArray();
        }

        using (var fs = new FileStream(psdPath, FileMode.Create, FileAccess.Write))
        using (var bw = new BinaryWriter(fs))
        {
            // 1. File Header Section (26 bytes)
            bw.Write(Encoding.ASCII.GetBytes("8BPS"));
            WriteBEU16(bw, 1);          // Version 1 (PSD)
            bw.Write(new byte[6]);      // Reserved
            WriteBEU16(bw, 4);          // Channels (RGBA)
            WriteBE32(bw, h);           // Height
            WriteBE32(bw, w);           // Width
            WriteBEU16(bw, 8);          // Depth (8 bits/channel)
            WriteBEU16(bw, 3);          // Color mode: RGB

            // 2. Color Mode Data Section (empty)
            WriteBE32(bw, 0);
            // 3. Image Resources Section (empty)
            WriteBE32(bw, 0);
            // 4. Layer and Mask Information Section
            int layerMaskSectionLen = 4 + layerInfoBytes.Length + 4;
            WriteBE32(bw, layerMaskSectionLen);
            WriteBE32(bw, layerInfoBytes.Length);
            bw.Write(layerInfoBytes);
            WriteBE32(bw, 0); // Global layer mask info length = 0

            // 5. Image Data Section (merged composite preview, Raw = 0, R, G, B, A planes)
            WriteBEU16(bw, 0);
            bw.Write(compR);
            bw.Write(compG);
            bw.Write(compB);
            bw.Write(compA);
        }
    }

    public static void ExportAll(string packPath, string exportDir)
    {
        byte[] data = File.ReadAllBytes(packPath);
        if (data.Length < 16 || Encoding.ASCII.GetString(data, 0, 8) != "SCPUP001")
            throw new InvalidDataException("Invalid SCPUP001 pack header");

        uint charCount = BitConverter.ToUInt32(data, 8);
        uint layersPerChar = BitConverter.ToUInt32(data, 12);
        int recSize = 4 + 24 + (int)layersPerChar * 8;
        Directory.CreateDirectory(exportDir);

        for (int c = 0; c < charCount; c++)
        {
            int off = 16 + c * recSize;
            byte id = data[off];
            string cname = (id < CharNames.Length) ? CharNames[id] : ("char_" + id);
            float neckX = BitConverter.ToSingle(data, off + 4);
            float neckY = BitConverter.ToSingle(data, off + 8);
            float chestX = BitConverter.ToSingle(data, off + 12);
            float chestY = BitConverter.ToSingle(data, off + 16);
            float foreheadX = BitConverter.ToSingle(data, off + 20);
            float foreheadY = BitConverter.ToSingle(data, off + 24);

            string cdir = Path.Combine(exportDir, cname);
            Directory.CreateDirectory(cdir);

            string rigJson = string.Format(
                CultureInfo.InvariantCulture,
                "{{\n  \"name\": \"{0}\",\n  \"neck_x\": {1:F4},\n  \"neck_y\": {2:F4},\n  \"chest_x\": {3:F4},\n  \"chest_y\": {4:F4},\n  \"forehead_x\": {5:F4},\n  \"forehead_y\": {6:F4}\n}}\n",
                cname, neckX, neckY, chestX, chestY, foreheadX, foreheadY
            );
            File.WriteAllText(Path.Combine(cdir, "rig.json"), rigJson, new UTF8Encoding(false));

            var psdLayers = new List<Tuple<string, byte[]>>();
            int canvasW = 1728;
            int canvasH = 2304;
            if (layersPerChar > 1)
            {
                uint loff1 = BitConverter.ToUInt32(data, off + 28 + 8);
                uint llen1 = BitConverter.ToUInt32(data, off + 28 + 12);
                if (llen1 > 0)
                {
                    byte[] probe = new byte[llen1];
                    Buffer.BlockCopy(data, (int)loff1, probe, 0, (int)llen1);
                    using (var ms = new MemoryStream(probe))
                    using (var img = new Bitmap(ms))
                    {
                        canvasW = img.Width;
                        canvasH = img.Height;
                    }
                }
            }

            for (int l = 0; l < layersPerChar; l++)
            {
                uint loff = BitConverter.ToUInt32(data, off + 28 + l * 8);
                uint llen = BitConverter.ToUInt32(data, off + 28 + l * 8 + 4);
                byte[] slice = new byte[llen];
                Buffer.BlockCopy(data, (int)loff, slice, 0, (int)llen);
                File.WriteAllBytes(Path.Combine(cdir, FileNames[l]), slice);
                byte[] bgra = LoadRgbaCanvas(slice, canvasW, canvasH, l == 0);
                psdLayers.Add(Tuple.Create(PsdLayerNames[l], bgra));
            }

            string psdPath = Path.Combine(cdir, cname + ".psd");
            WriteLayeredPsd(psdPath, canvasW, canvasH, psdLayers);
            var fi = new FileInfo(psdPath);
            Console.WriteLine(string.Format("Exported [{0}] -> {1} ({2:F2} MB, 9 layers + rig.json)",
                cname, psdPath, fi.Length / (1024.0 * 1024.0)));
        }
    }

    private static float ExtractJsonFloat(string json, string key, float fallback)
    {
        string pat = "\"" + key + "\":";
        int idx = json.IndexOf(pat, StringComparison.Ordinal);
        if (idx < 0) return fallback;
        int start = idx + pat.Length;
        while (start < json.Length && (json[start] == ' ' || json[start] == '\t')) start++;
        int end = start;
        while (end < json.Length && (char.IsDigit(json[end]) || json[end] == '.' || json[end] == '-')) end++;
        float v;
        return float.TryParse(json.Substring(start, end - start), NumberStyles.Float, CultureInfo.InvariantCulture, out v) ? v : fallback;
    }

    public static void RepackAll(string exportDir, string packPath)
    {
        int charCount = CharNames.Length;
        const int layersPerChar = 9;
        var pivots = new List<float[]>();
        var blobs = new List<byte[][]>();

        for (int c = 0; c < charCount; c++)
        {
            string cdir = Path.Combine(exportDir, CharNames[c]);
            string rig = File.ReadAllText(Path.Combine(cdir, "rig.json"), Encoding.UTF8);
            pivots.Add(new float[] {
                ExtractJsonFloat(rig, "neck_x", 0.5f),
                ExtractJsonFloat(rig, "neck_y", 0.46f),
                ExtractJsonFloat(rig, "chest_x", 0.5f),
                ExtractJsonFloat(rig, "chest_y", 0.64f),
                ExtractJsonFloat(rig, "forehead_x", 0.5f),
                ExtractJsonFloat(rig, "forehead_y", 0.22f)
            });
            var ls = new byte[layersPerChar][];
            for (int l = 0; l < layersPerChar; l++)
                ls[l] = File.ReadAllBytes(Path.Combine(cdir, FileNames[l]));
            blobs.Add(ls);
        }

        int headerSize = 8 + 4 + 4 + charCount * (4 + 24 + layersPerChar * 8);
        using (var fs = new FileStream(packPath, FileMode.Create, FileAccess.Write))
        using (var bw = new BinaryWriter(fs))
        {
            bw.Write(Encoding.ASCII.GetBytes("SCPUP001"));
            bw.Write((uint)charCount);
            bw.Write((uint)layersPerChar);
            uint curOff = (uint)headerSize;
            for (int c = 0; c < charCount; c++)
            {
                bw.Write((byte)c); bw.Write((byte)0); bw.Write((byte)0); bw.Write((byte)0);
                for (int p = 0; p < 6; p++) bw.Write(pivots[c][p]);
                for (int l = 0; l < layersPerChar; l++)
                {
                    bw.Write(curOff);
                    bw.Write((uint)blobs[c][l].Length);
                    curOff += (uint)blobs[c][l].Length;
                }
            }
            for (int c = 0; c < charCount; c++)
                for (int l = 0; l < layersPerChar; l++)
                    bw.Write(blobs[c][l]);
        }
        var fi = new FileInfo(packPath);
        Console.WriteLine(string.Format("Repacked {0} ({1:F2} MB)", packPath, fi.Length / (1024.0 * 1024.0)));
    }
}
"@

Add-Type -TypeDefinition $cs -ReferencedAssemblies System.Drawing

if ($Repack) {
    [PuppetPsdTool]::RepackAll($ExportDir, $PackPath)
} else {
    [PuppetPsdTool]::ExportAll($PackPath, $ExportDir)
}
