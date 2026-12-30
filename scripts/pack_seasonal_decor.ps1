<#
.SYNOPSIS
  Packs Nano Banana seasonal decoration sheets & ambient backdrops into offline `assets\seasonal_decor.scpak` (`SCDEC001`).
  Uses built-in .NET `System.Drawing` (zero external dependencies) with chroma-key alpha matting,
  edge spill decontamination, tight auto-crop, HighQualityBicubic DPI sizing, and procedural Fluent-3D
  kawaii fallback for any missing sheet.
#>
param(
    [string]$SourceDir = "C:\Users\mangoau\.gemini\antigravity\brain\b28dae78-603e-4014-a010-5e14c49c70a9",
    [string]$ActionOrbsSheet = "C:\Users\mangoau\.gemini\antigravity\brain\e748e5ff-dfbd-4574-b2e2-0b018b1f05f5\seasonal_rolling_orbs_sheet_1798620278457.jpg",
    [string]$OutPath = "c:\Users\mangoau\DeskBox\my_desktop\supercopy\assets\seasonal_decor.scpak"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$csCode = @'
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;

public static class DecorPacker {
    public static byte[] EncodePng(Bitmap bmp) {
        using (var ms = new MemoryStream()) {
            bmp.Save(ms, ImageFormat.Png);
            return ms.ToArray();
        }
    }

    public static byte[] EncodeJpeg(Bitmap src, int targetW, int targetH, long quality) {
        using (var dst = new Bitmap(targetW, targetH, PixelFormat.Format24bppRgb))
        using (var g = Graphics.FromImage(dst)) {
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.SmoothingMode = SmoothingMode.HighQuality;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.DrawImage(src, 0, 0, targetW, targetH);

            ImageCodecInfo jpg = null;
            foreach (var c in ImageCodecInfo.GetImageEncoders()) {
                if (c.FormatID == ImageFormat.Jpeg.Guid) { jpg = c; break; }
            }
            using (var ep = new EncoderParameters(1))
            using (var ms = new MemoryStream()) {
                ep.Param[0] = new EncoderParameter(Encoder.Quality, quality);
                dst.Save(ms, jpg, ep);
                return ms.ToArray();
            }
        }
    }

    // Extracts one cell from a 2x3 chroma-keyed Nano Banana sheet, performs soft alpha matting +
    // spill decontamination, tight-crops, and resizes smoothly into a square RGBA PNG.
    public static byte[] ExtractCellFromSheet(Bitmap sheet, int row, int col, string chromaMode, int outSize) {
        int cw = sheet.Width / 3;
        int ch = sheet.Height / 2;
        int x0 = col * cw;
        int y0 = row * ch;
        // Trim 3% outer margin inside each cell to avoid any neighbor bleed.
        int padX = Math.Max(4, cw / 36);
        int padY = Math.Max(4, ch / 36);
        int rx = x0 + padX;
        int ry = y0 + padY;
        int rw = Math.Max(16, cw - padX * 2);
        int rh = Math.Max(16, ch - padY * 2);

        using (var cell = new Bitmap(rw, rh, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(cell)) {
                g.DrawImage(sheet, new Rectangle(0, 0, rw, rh), new Rectangle(rx, ry, rw, rh), GraphicsUnit.Pixel);
            }
            var rect = new Rectangle(0, 0, rw, rh);
            var bd = cell.LockBits(rect, ImageLockMode.ReadWrite, PixelFormat.Format32bppArgb);
            int bytes = Math.Abs(bd.Stride) * rh;
            byte[] px = new byte[bytes];
            Marshal.Copy(bd.Scan0, px, 0, bytes);

            // Sample average corner background RGB from 4 corners of the cell.
            int[,] corners = new int[,] { {2,2}, {rw-3,2}, {2,rh-3}, {rw-3,rh-3} };
            double bgR = 0, bgG = 0, bgB = 0;
            for (int k = 0; k < 4; k++) {
                int idx = corners[k,1] * bd.Stride + corners[k,0] * 4;
                bgB += px[idx]; bgG += px[idx + 1]; bgR += px[idx + 2];
            }
            bgR /= 4.0; bgG /= 4.0; bgB /= 4.0;

            int minX = rw, minY = rh, maxX = -1, maxY = -1;
            for (int y = 0; y < rh; y++) {
                int rowOff = y * bd.Stride;
                for (int x = 0; x < rw; x++) {
                    int i = rowOff + x * 4;
                    double b = px[i], g = px[i + 1], r = px[i + 2];

                    double chromaExcess;
                    if (chromaMode == "magenta") {
                        double dr = r - bgR, dg = g - bgG, db = b - bgB;
                        double dist = Math.Sqrt(dr * dr + dg * dg + db * db);
                        double magDominance = Math.Min(r, b) - g;
                        chromaExcess = (dist < 115 && magDominance > 35) ? (1.0 - dist / 115.0) : 0.0;
                        if (magDominance > 55 && dist < 155) {
                            double spill = Math.Min(1.0, (magDominance - 40.0) / 140.0);
                            double avg = (r + b) * 0.5;
                            double clampVal = Math.Min(avg, g + 35.0);
                            r = r * (1.0 - spill) + clampVal * spill;
                            b = b * (1.0 - spill) + clampVal * spill;
                        }
                    } else if (chromaMode == "blue") {
                        double dr = r - bgR, dg = g - bgG, db = b - bgB;
                        double dist = Math.Sqrt(dr * dr + dg * dg + db * db);
                        double blueDom = b - Math.Max(r, g);
                        chromaExcess = (dist < 120 && blueDom > 30) ? (1.0 - dist / 120.0) : 0.0;
                        if (blueDom > 45 && dist < 160) {
                            double spill = Math.Min(1.0, (blueDom - 35.0) / 135.0);
                            double cap = Math.Max(r, g) + 28.0;
                            b = b * (1.0 - spill) + Math.Min(b, cap) * spill;
                        }
                    } else { // green
                        double dr = r - bgR, dg = g - bgG, db = b - bgB;
                        double dist = Math.Sqrt(dr * dr + dg * dg + db * db);
                        double greenDom = g - Math.Max(r, b);
                        chromaExcess = (dist < 125 && greenDom > 26) ? (1.0 - dist / 125.0) : 0.0;
                        if (greenDom > 38 && dist < 165) {
                            double spill = Math.Min(1.0, (greenDom - 28.0) / 130.0);
                            double cap = Math.Max(r, b) + 20.0;
                            g = g * (1.0 - spill) + Math.Min(g, cap) * spill;
                        }
                    }

                    double alphaF = 1.0 - Math.Min(1.0, Math.Max(0.0, chromaExcess * 1.45));
                    byte a = (byte)Math.Round(alphaF * 255.0);
                    if (a < 18) { a = 0; r = 0; g = 0; b = 0; }
                    px[i] = (byte)Math.Max(0, Math.Min(255, (int)b));
                    px[i + 1] = (byte)Math.Max(0, Math.Min(255, (int)g));
                    px[i + 2] = (byte)Math.Max(0, Math.Min(255, (int)r));
                    px[i + 3] = a;

                    if (a > 36) {
                        if (x < minX) minX = x;
                        if (y < minY) minY = y;
                        if (x > maxX) maxX = x;
                        if (y > maxY) maxY = y;
                    }
                }
            }
            Marshal.Copy(px, 0, bd.Scan0, bytes);
            cell.UnlockBits(bd);

            if (maxX <= minX || maxY <= minY) {
                minX = 0; minY = 0; maxX = rw - 1; maxY = rh - 1;
            }
            int bw = maxX - minX + 1;
            int bh = maxY - minY + 1;
            int side = Math.Max(bw, bh);
            int margin = Math.Max(2, (int)(outSize * 0.05));
            int avail = outSize - margin * 2;
            float scale = (float)avail / side;
            float dw = bw * scale;
            float dh = bh * scale;
            float dx = (outSize - dw) * 0.5f;
            float dy = (outSize - dh) * 0.5f;

            using (var finalBmp = new Bitmap(outSize, outSize, PixelFormat.Format32bppArgb))
            using (var g = Graphics.FromImage(finalBmp)) {
                g.Clear(Color.Transparent);
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.SmoothingMode = SmoothingMode.HighQuality;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                g.DrawImage(cell, new RectangleF(dx, dy, dw, dh), new RectangleF(minX, minY, bw, bh), GraphicsUnit.Pixel);
                return EncodePng(finalBmp);
            }
        }
    }

    // Extracts existing (theme, slot) blobs from a previously packed SCDEC001 file so adding new
    // slots (e.g. slot 7 ActionOrb) preserves existing Nano Banana art byte-for-byte.
    public static byte[][][] LoadExistingPack(string path) {
        if (!File.Exists(path)) return null;
        byte[] data = File.ReadAllBytes(path);
        if (data.Length < 16) return null;
        string magic = System.Text.Encoding.ASCII.GetString(data, 0, 8);
        if (magic != "SCDEC001") return null;
        int themes = BitConverter.ToInt32(data, 8);
        int slots = BitConverter.ToInt32(data, 12);
        if (themes <= 0 || slots <= 0) return null;
        int tableEnd = 16 + themes * slots * 8;
        if (tableEnd > data.Length) return null;
        var res = new byte[themes][][];
        for (int t = 0; t < themes; t++) {
            res[t] = new byte[slots][];
            for (int s = 0; s < slots; s++) {
                int recOff = 16 + (t * slots + s) * 8;
                int off = BitConverter.ToInt32(data, recOff);
                int len = BitConverter.ToInt32(data, recOff + 4);
                if (len > 0 && off >= tableEnd && off + len <= data.Length) {
                    byte[] blob = new byte[len];
                    Buffer.BlockCopy(data, off, blob, 0, len);
                    res[t][s] = blob;
                }
            }
        }
        return res;
    }

    public static byte[] RenderProceduralActionOrb(string theme, int outSize) {
        int s = outSize * 2;
        using (var hi = new Bitmap(s, s, PixelFormat.Format32bppArgb))
        using (var g = Graphics.FromImage(hi)) {
            g.Clear(Color.Transparent);
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            Color c1 = Color.FromArgb(255, 252, 254, 255);
            Color c2 = Color.FromArgb(255, 198, 224, 248);
            if (theme == "cny") {
                c1 = Color.FromArgb(255, 255, 96, 68);
                c2 = Color.FromArgb(255, 192, 26, 26);
            } else if (theme == "easter") {
                c1 = Color.FromArgb(255, 255, 206, 232);
                c2 = Color.FromArgb(255, 166, 210, 255);
            } else if (theme == "sakura") {
                c1 = Color.FromArgb(255, 255, 194, 220);
                c2 = Color.FromArgb(255, 238, 120, 174);
            } else if (theme == "mid_autumn") {
                c1 = Color.FromArgb(255, 255, 236, 132);
                c2 = Color.FromArgb(255, 226, 148, 28);
            } else if (theme == "halloween") {
                c1 = Color.FromArgb(255, 255, 168, 48);
                c2 = Color.FromArgb(255, 214, 76, 14);
            }
            using (var br = new LinearGradientBrush(new RectangleF(s*0.08f, s*0.08f, s*0.84f, s*0.84f), c1, c2, 45f)) {
                g.FillEllipse(br, s*0.08f, s*0.08f, s*0.84f, s*0.84f);
            }
            using (var hiBr = new SolidBrush(Color.FromArgb(140, 255, 255, 255))) {
                g.FillEllipse(hiBr, s*0.22f, s*0.18f, s*0.32f, s*0.20f);
            }
            using (var outBmp = new Bitmap(outSize, outSize, PixelFormat.Format32bppArgb))
            using (var og = Graphics.FromImage(outBmp)) {
                og.Clear(Color.Transparent);
                og.InterpolationMode = InterpolationMode.HighQualityBicubic;
                og.DrawImage(hi, 0, 0, outSize, outSize);
                return EncodePng(outBmp);
            }
        }
    }

    // Supersampled 4x glossy Fluent-3D kawaii vector renderer for themes awaiting Nano Banana quota reset.
    public static byte[] RenderProceduralSlot(string theme, int slot, int outSize) {
        int s = outSize * 2;
        using (var hi = new Bitmap(s, s, PixelFormat.Format32bppArgb))
        using (var g = Graphics.FromImage(hi)) {
            g.Clear(Color.Transparent);
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;

            Action<float,float,float,float,Color,Color> glossyEllipse = (x,y,w,h,c1,c2) => {
                using (var br = new LinearGradientBrush(new RectangleF(x, y, w, h), c1, c2, 45f)) {
                    g.FillEllipse(br, x, y, w, h);
                }
                using (var hiBr = new SolidBrush(Color.FromArgb(115, 255, 255, 255))) {
                    g.FillEllipse(hiBr, x + w * 0.18f, y + h * 0.12f, w * 0.36f, h * 0.22f);
                }
            };

            Action<float,float,float,float> drawJackOLantern = (px, py, pw, ph) => {
                // Curly green stem + tiny vine tendril at top
                using (var stemPath = new GraphicsPath()) {
                    stemPath.AddBezier(
                        px + pw * 0.44f, py + ph * 0.14f,
                        px + pw * 0.46f, py - ph * 0.06f,
                        px + pw * 0.62f, py - ph * 0.10f,
                        px + pw * 0.65f, py - ph * 0.01f);
                    stemPath.AddLine(px + pw * 0.65f, py - ph * 0.01f, px + pw * 0.56f, py + ph * 0.14f);
                    stemPath.CloseFigure();
                    using (var stBr = new LinearGradientBrush(new RectangleF(px + pw * 0.40f, py - ph * 0.12f, pw * 0.30f, ph * 0.30f), Color.FromArgb(255, 134, 214, 82), Color.FromArgb(255, 58, 120, 36), 45f)) {
                        g.FillPath(stBr, stemPath);
                    }
                }
                using (var vinePen = new Pen(Color.FromArgb(220, 96, 178, 56), Math.Max(2f, pw * 0.032f))) {
                    vinePen.StartCap = LineCap.Round;
                    vinePen.EndCap = LineCap.Round;
                    g.DrawBezier(vinePen,
                        px + pw * 0.56f, py + ph * 0.05f,
                        px + pw * 0.72f, py - ph * 0.06f,
                        px + pw * 0.80f, py + ph * 0.06f,
                        px + pw * 0.70f, py + ph * 0.11f);
                }
                // Soft warm shadow beneath
                using (var shBr = new SolidBrush(Color.FromArgb(65, 52, 16, 6))) {
                    g.FillEllipse(shBr, px + pw * 0.08f, py + ph * 0.86f, pw * 0.84f, ph * 0.12f);
                }
                // 5 layered 3D pumpkin ribs (outer back -> mid -> center front)
                Action<float,float,float,float,Color,Color> drawRib = (rx, ry, rw, rh, c1, c2) => {
                    using (var rBr = new LinearGradientBrush(new RectangleF(rx, ry, rw, rh), c1, c2, 55f)) {
                        g.FillEllipse(rBr, rx, ry, rw, rh);
                    }
                    using (var crease = new Pen(Color.FromArgb(90, 146, 42, 6), Math.Max(1.5f, pw * 0.018f))) {
                        g.DrawEllipse(crease, rx, ry, rw, rh);
                    }
                };
                drawRib(px + pw * 0.02f, py + ph * 0.15f, pw * 0.44f, ph * 0.76f, Color.FromArgb(255, 255, 146, 36), Color.FromArgb(255, 198, 66, 10));
                drawRib(px + pw * 0.54f, py + ph * 0.15f, pw * 0.44f, ph * 0.76f, Color.FromArgb(255, 255, 146, 36), Color.FromArgb(255, 198, 66, 10));
                drawRib(px + pw * 0.14f, py + ph * 0.11f, pw * 0.44f, ph * 0.82f, Color.FromArgb(255, 255, 168, 52), Color.FromArgb(255, 224, 86, 16));
                drawRib(px + pw * 0.42f, py + ph * 0.11f, pw * 0.44f, ph * 0.82f, Color.FromArgb(255, 255, 168, 52), Color.FromArgb(255, 224, 86, 16));
                drawRib(px + pw * 0.27f, py + ph * 0.09f, pw * 0.46f, ph * 0.86f, Color.FromArgb(255, 255, 188, 72), Color.FromArgb(255, 236, 98, 18));
                // Specular glossy shine on upper ribs
                using (var hiBr = new SolidBrush(Color.FromArgb(110, 255, 248, 220))) {
                    g.FillEllipse(hiBr, px + pw * 0.34f, py + ph * 0.15f, pw * 0.22f, ph * 0.14f);
                }
                using (var hiBr2 = new SolidBrush(Color.FromArgb(75, 255, 248, 220))) {
                    g.FillEllipse(hiBr2, px + pw * 0.16f, py + ph * 0.22f, pw * 0.12f, ph * 0.10f);
                }
                // Carved glowing Jack-o'-Lantern face (dark carved rim + warm golden inner candle glow)
                PointF[] leftEye = new PointF[] {
                    new PointF(px + pw * 0.26f, py + ph * 0.48f),
                    new PointF(px + pw * 0.35f, py + ph * 0.33f),
                    new PointF(px + pw * 0.43f, py + ph * 0.48f)
                };
                PointF[] rightEye = new PointF[] {
                    new PointF(px + pw * 0.57f, py + ph * 0.48f),
                    new PointF(px + pw * 0.65f, py + ph * 0.33f),
                    new PointF(px + pw * 0.74f, py + ph * 0.48f)
                };
                PointF[] nose = new PointF[] {
                    new PointF(px + pw * 0.46f, py + ph * 0.57f),
                    new PointF(px + pw * 0.50f, py + ph * 0.49f),
                    new PointF(px + pw * 0.54f, py + ph * 0.57f)
                };
                PointF[] grin = new PointF[] {
                    new PointF(px + pw * 0.24f, py + ph * 0.62f),
                    new PointF(px + pw * 0.34f, py + ph * 0.67f),
                    new PointF(px + pw * 0.39f, py + ph * 0.62f),
                    new PointF(px + pw * 0.46f, py + ph * 0.67f),
                    new PointF(px + pw * 0.54f, py + ph * 0.67f),
                    new PointF(px + pw * 0.61f, py + ph * 0.62f),
                    new PointF(px + pw * 0.66f, py + ph * 0.67f),
                    new PointF(px + pw * 0.76f, py + ph * 0.62f),
                    new PointF(px + pw * 0.67f, py + ph * 0.78f),
                    new PointF(px + pw * 0.56f, py + ph * 0.74f),
                    new PointF(px + pw * 0.50f, py + ph * 0.80f),
                    new PointF(px + pw * 0.44f, py + ph * 0.74f),
                    new PointF(px + pw * 0.33f, py + ph * 0.78f)
                };
                using (var rimPen = new Pen(Color.FromArgb(255, 86, 26, 8), Math.Max(2f, pw * 0.028f))) {
                    rimPen.LineJoin = LineJoin.Round;
                    using (var glowBr = new LinearGradientBrush(new RectangleF(px + pw * 0.22f, py + ph * 0.32f, pw * 0.56f, ph * 0.50f), Color.FromArgb(255, 255, 246, 152), Color.FromArgb(255, 255, 174, 34), 90f)) {
                        g.FillPolygon(glowBr, leftEye); g.DrawPolygon(rimPen, leftEye);
                        g.FillPolygon(glowBr, rightEye); g.DrawPolygon(rimPen, rightEye);
                        g.FillPolygon(glowBr, nose); g.DrawPolygon(rimPen, nose);
                        g.FillPolygon(glowBr, grin); g.DrawPolygon(rimPen, grin);
                    }
                }
            };

            Action<float,float,float,float> drawCuteGhost = (gx, gy, gw, gh) => {
                // Wavy scalloped chibi ghost body
                using (var gp = new GraphicsPath()) {
                    gp.AddArc(gx + gw * 0.08f, gy + gh * 0.04f, gw * 0.84f, gh * 0.68f, 180, 180);
                    gp.AddLine(gx + gw * 0.92f, gy + gh * 0.38f, gx + gw * 0.94f, gy + gh * 0.84f);
                    gp.AddBezier(gx + gw * 0.94f, gy + gh * 0.84f, gx + gw * 0.84f, gy + gh * 0.98f, gx + gw * 0.72f, gy + gh * 0.98f, gx + gw * 0.64f, gy + gh * 0.86f);
                    gp.AddBezier(gx + gw * 0.64f, gy + gh * 0.86f, gx + gw * 0.56f, gy + gh * 0.99f, gx + gw * 0.44f, gy + gh * 0.99f, gx + gw * 0.36f, gy + gh * 0.86f);
                    gp.AddBezier(gx + gw * 0.36f, gy + gh * 0.86f, gx + gw * 0.28f, gy + gh * 0.98f, gx + gw * 0.16f, gy + gh * 0.98f, gx + gw * 0.06f, gy + gh * 0.84f);
                    gp.CloseFigure();
                    using (var bodyBr = new LinearGradientBrush(new RectangleF(gx, gy, gw, gh), Color.FromArgb(255, 255, 255, 255), Color.FromArgb(255, 212, 220, 250), 55f)) {
                        g.FillPath(bodyBr, gp);
                    }
                    using (var outPen = new Pen(Color.FromArgb(110, 160, 170, 220), Math.Max(1.5f, gw * 0.02f))) {
                        g.DrawPath(outPen, gp);
                    }
                }
                // Glossy head highlight
                using (var gHi = new SolidBrush(Color.FromArgb(150, 255, 255, 255))) {
                    g.FillEllipse(gHi, gx + gw * 0.24f, gy + gh * 0.12f, gw * 0.30f, gh * 0.16f);
                }
                // Cute sparkly eyes + rosy cheeks + tiny smile
                using (var eye = new SolidBrush(Color.FromArgb(255, 42, 34, 68))) {
                    g.FillEllipse(eye, gx + gw * 0.32f, gy + gh * 0.38f, gw * 0.11f, gh * 0.14f);
                    g.FillEllipse(eye, gx + gw * 0.57f, gy + gh * 0.38f, gw * 0.11f, gh * 0.14f);
                }
                using (var spk = new SolidBrush(Color.White)) {
                    g.FillEllipse(spk, gx + gw * 0.35f, gy + gh * 0.40f, gw * 0.04f, gh * 0.05f);
                    g.FillEllipse(spk, gx + gw * 0.60f, gy + gh * 0.40f, gw * 0.04f, gh * 0.05f);
                }
                using (var cheek = new SolidBrush(Color.FromArgb(155, 255, 134, 174))) {
                    g.FillEllipse(cheek, gx + gw * 0.20f, gy + gh * 0.52f, gw * 0.14f, gh * 0.08f);
                    g.FillEllipse(cheek, gx + gw * 0.66f, gy + gh * 0.52f, gw * 0.14f, gh * 0.08f);
                }
                using (var smile = new Pen(Color.FromArgb(255, 58, 44, 88), Math.Max(1.8f, gw * 0.032f))) {
                    smile.StartCap = LineCap.Round;
                    smile.EndCap = LineCap.Round;
                    g.DrawArc(smile, gx + gw * 0.41f, gy + gh * 0.50f, gw * 0.18f, gh * 0.12f, 15, 150);
                }
            };

            if (theme == "mid_autumn") {
                if (slot == 0) { // Jade-rabbit ears + golden crescent halo
                    glossyEllipse(s*0.18f, s*0.08f, s*0.24f, s*0.64f, Color.FromArgb(255,255,252,248), Color.FromArgb(255,222,226,242));
                    glossyEllipse(s*0.24f, s*0.18f, s*0.12f, s*0.44f, Color.FromArgb(255,255,196,214), Color.FromArgb(255,240,148,176));
                    glossyEllipse(s*0.58f, s*0.08f, s*0.24f, s*0.64f, Color.FromArgb(255,255,252,248), Color.FromArgb(255,222,226,242));
                    glossyEllipse(s*0.64f, s*0.18f, s*0.12f, s*0.44f, Color.FromArgb(255,255,196,214), Color.FromArgb(255,240,148,176));
                    glossyEllipse(s*0.33f, s*0.48f, s*0.34f, s*0.34f, Color.FromArgb(255,255,232,120), Color.FromArgb(255,236,162,32));
                } else if (slot == 1) { // Golden mooncake charm
                    glossyEllipse(s*0.12f, s*0.12f, s*0.76f, s*0.76f, Color.FromArgb(255,248,196,88), Color.FromArgb(255,196,118,28));
                    using (var pen = new Pen(Color.FromArgb(210, 255, 240, 178), s * 0.05f)) {
                        g.DrawEllipse(pen, s*0.24f, s*0.24f, s*0.52f, s*0.52f);
                    }
                } else if (slot == 2) { // Floating glowing sky lantern
                    glossyEllipse(s*0.18f, s*0.10f, s*0.64f, s*0.72f, Color.FromArgb(255,255,224,130), Color.FromArgb(255,236,120,42));
                    using (var br = new SolidBrush(Color.FromArgb(230, 255, 248, 200))) {
                        g.FillEllipse(br, s*0.35f, s*0.58f, s*0.30f, s*0.24f);
                    }
                } else if (slot == 3) { // Golden osmanthus blossom
                    for (int k = 0; k < 4; k++) {
                        double ang = k * Math.PI * 0.5;
                        float cx = s*0.5f + (float)Math.Cos(ang) * s*0.20f;
                        float cy = s*0.5f + (float)Math.Sin(ang) * s*0.20f;
                        glossyEllipse(cx - s*0.18f, cy - s*0.18f, s*0.36f, s*0.36f, Color.FromArgb(255,255,234,116), Color.FromArgb(255,236,174,34));
                    }
                    glossyEllipse(s*0.40f, s*0.40f, s*0.20f, s*0.20f, Color.FromArgb(255,255,248,210), Color.FromArgb(255,245,198,64));
                } else if (slot == 4) { // Corner full moon + clouds + osmanthus
                    glossyEllipse(s*0.36f, s*0.08f, s*0.54f, s*0.54f, Color.FromArgb(255,255,240,152), Color.FromArgb(255,235,168,46));
                    glossyEllipse(s*0.14f, s*0.42f, s*0.42f, s*0.24f, Color.FromArgb(220,168,186,248), Color.FromArgb(210,96,112,188));
                    glossyEllipse(s*0.42f, s*0.50f, s*0.48f, s*0.26f, Color.FromArgb(230,192,208,255), Color.FromArgb(215,112,126,204));
                } else { // Chibi jade rabbit hugging glowing crescent moon
                    glossyEllipse(s*0.14f, s*0.22f, s*0.72f, s*0.70f, Color.FromArgb(255,255,234,126), Color.FromArgb(255,238,162,36));
                    glossyEllipse(s*0.30f, s*0.08f, s*0.14f, s*0.36f, Color.FromArgb(255,255,252,250), Color.FromArgb(255,228,232,246));
                    glossyEllipse(s*0.52f, s*0.08f, s*0.14f, s*0.36f, Color.FromArgb(255,255,252,250), Color.FromArgb(255,228,232,246));
                    glossyEllipse(s*0.26f, s*0.32f, s*0.46f, s*0.44f, Color.FromArgb(255,255,254,255), Color.FromArgb(255,228,234,248));
                    using (var eye = new SolidBrush(Color.FromArgb(255, 42, 36, 62))) {
                        g.FillEllipse(eye, s*0.38f, s*0.50f, s*0.06f, s*0.07f);
                        g.FillEllipse(eye, s*0.54f, s*0.50f, s*0.06f, s*0.07f);
                    }
                    using (var cheek = new SolidBrush(Color.FromArgb(140, 255, 148, 178))) {
                        g.FillEllipse(cheek, s*0.32f, s*0.56f, s*0.08f, s*0.05f);
                        g.FillEllipse(cheek, s*0.58f, s*0.56f, s*0.08f, s*0.05f);
                    }
                }
            } else { // halloween
                if (slot == 0) { // Cute glossy purple witch hat with orange band & gold buckle
                    glossyEllipse(s*0.06f, s*0.64f, s*0.88f, s*0.26f, Color.FromArgb(255,148,74,238), Color.FromArgb(255,76,32,148));
                    PointF[] cone = new PointF[] { new PointF(s*0.54f, s*0.08f), new PointF(s*0.20f, s*0.74f), new PointF(s*0.80f, s*0.74f) };
                    using (var br = new LinearGradientBrush(new RectangleF(s*0.2f, s*0.08f, s*0.6f, s*0.68f), Color.FromArgb(255,168,94,252), Color.FromArgb(255,82,34,158), 45f)) {
                        g.FillPolygon(br, cone);
                    }
                    using (var band = new SolidBrush(Color.FromArgb(255, 255, 138, 36))) {
                        g.FillRectangle(band, s*0.26f, s*0.60f, s*0.48f, s*0.11f);
                    }
                    using (var buck = new Pen(Color.FromArgb(255, 255, 218, 86), s * 0.04f)) {
                        g.DrawRectangle(buck, s*0.43f, s*0.59f, s*0.14f, s*0.13f);
                    }
                } else if (slot == 1) { // Glossy 3D Jack-o'-Lantern pumpkin charm
                    drawJackOLantern(s * 0.08f, s * 0.14f, s * 0.84f, s * 0.78f);
                } else if (slot == 2) { // Adorable floating chibi wavy white ghost
                    drawCuteGhost(s * 0.16f, s * 0.08f, s * 0.68f, s * 0.84f);
                } else if (slot == 3) { // Glossy Halloween orange-purple candy
                    glossyEllipse(s*0.24f, s*0.28f, s*0.52f, s*0.44f, Color.FromArgb(255,255,154,48), Color.FromArgb(255,156,64,234));
                    PointF[] leftW = new PointF[] { new PointF(s*0.08f, s*0.32f), new PointF(s*0.28f, s*0.50f), new PointF(s*0.08f, s*0.68f) };
                    PointF[] rightW = new PointF[] { new PointF(s*0.92f, s*0.32f), new PointF(s*0.72f, s*0.50f), new PointF(s*0.92f, s*0.68f) };
                    using (var br = new SolidBrush(Color.FromArgb(255, 255, 186, 68))) {
                        g.FillPolygon(br, leftW);
                        g.FillPolygon(br, rightW);
                    }
                } else if (slot == 4) { // Corner autumn vine + glowing Jack-o'-Lantern + purple stars
                    glossyEllipse(s*0.10f, s*0.14f, s*0.26f, s*0.26f, Color.FromArgb(220,168,94,252), Color.FromArgb(220,94,42,180));
                    drawJackOLantern(s * 0.30f, s * 0.24f, s * 0.62f, s * 0.58f);
                    glossyEllipse(s*0.16f, s*0.66f, s*0.20f, s*0.20f, Color.FromArgb(230,255,220,96), Color.FromArgb(230,236,154,32));
                } else { // Hero centerpiece: 3D glowing Jack-o'-Lantern pumpkin + cute wavy chibi ghost
                    drawJackOLantern(s * 0.06f, s * 0.24f, s * 0.66f, s * 0.66f);
                    drawCuteGhost(s * 0.52f, s * 0.12f, s * 0.42f, s * 0.56f);
                }
            }

            using (var outBmp = new Bitmap(outSize, outSize, PixelFormat.Format32bppArgb))
            using (var og = Graphics.FromImage(outBmp)) {
                og.Clear(Color.Transparent);
                og.InterpolationMode = InterpolationMode.HighQualityBicubic;
                og.DrawImage(hi, 0, 0, outSize, outSize);
                return EncodePng(outBmp);
            }
        }
    }
}
'@

Add-Type -TypeDefinition $csCode -ReferencedAssemblies System.Drawing

function Find-LatestFile([string]$pattern) {
    $f = Get-ChildItem -Path $SourceDir -Filter $pattern -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($null -ne $f) { return $f.FullName }
    return $null
}

# Canonical order matching SeasonalTheme enum in src/ui/theme.rs:
# 0=cny, 1=easter, 2=sakura, 3=mid_autumn, 4=halloween, 5=christmas
$themes = @(
    @{ Id = "cny";        Sheet = "cny_sheet_v2_*.jpg";      Chroma = "green";   Backdrop = "cny_backdrop_*.jpg" },
    @{ Id = "easter";     Sheet = "easter_sheet_*.jpg";      Chroma = "blue";    Backdrop = "easter_backdrop_*.jpg" },
    @{ Id = "sakura";     Sheet = "sakura_sheet_*.jpg";      Chroma = "green";   Backdrop = "sakura_backdrop_*.jpg" },
    @{ Id = "mid_autumn"; Sheet = "mid_autumn_sheet*.jpg";   Chroma = "green";   Backdrop = "mid_autumn_backdrop_*.jpg" },
    @{ Id = "halloween";  Sheet = "halloween_sheet_v2_*.jpg"; Chroma = "green";  Backdrop = "halloween_backdrop_*.jpg" },
    @{ Id = "christmas";  Sheet = "christmas_sheet_*.jpg";   Chroma = "magenta"; Backdrop = "christmas_backdrop_*.jpg" }
)

# Slot sizes: [0]=hat 128, [1]=charm 96, [2]=sprite_a 96, [3]=sprite_b 96, [4]=corner 384, [5]=centerpiece 320, [6]=backdrop 1440x810, [7]=action_orb 256
$slotSizes = @(128, 96, 96, 96, 384, 320)
$cellCoords = @( @(0,0), @(0,1), @(0,2), @(1,0), @(1,1), @(1,2) )

$existingPack = [DecorPacker]::LoadExistingPack($OutPath)
$orbsBmp = $null
if ($ActionOrbsSheet -and (Test-Path -LiteralPath $ActionOrbsSheet)) {
    $orbsBmp = [System.Drawing.Bitmap]::FromFile($ActionOrbsSheet)
}

$allBlobs = New-Object System.Collections.Generic.List[byte[]]

try {
for ($tIdx = 0; $tIdx -lt $themes.Count; $tIdx++) {
    $t = $themes[$tIdx]
    $sheetPath = Find-LatestFile $t.Sheet
    $bgPath = Find-LatestFile $t.Backdrop
    $hasExisting = ($null -ne $existingPack) -and ($tIdx -lt $existingPack.Length)
    Write-Host "Packing theme [$($t.Id)] sheet=$([bool]$sheetPath) backdrop=$([bool]$bgPath) existing=$hasExisting orbs=$([bool]$orbsBmp)"

    if ($sheetPath) {
        $sheetBmp = [System.Drawing.Bitmap]::FromFile($sheetPath)
        try {
            for ($slot = 0; $slot -lt 6; $slot++) {
                $rc = $cellCoords[$slot]
                $blob = [DecorPacker]::ExtractCellFromSheet($sheetBmp, $rc[0], $rc[1], $t.Chroma, $slotSizes[$slot])
                $allBlobs.Add($blob)
            }
        } finally {
            $sheetBmp.Dispose()
        }
    } elseif ($hasExisting) {
        for ($slot = 0; $slot -lt 6; $slot++) {
            $prev = $existingPack[$tIdx][$slot]
            if ($null -ne $prev -and $prev.Length -gt 0) {
                $allBlobs.Add($prev)
            } else {
                $allBlobs.Add([DecorPacker]::RenderProceduralSlot($t.Id, $slot, $slotSizes[$slot]))
            }
        }
    } else {
        for ($slot = 0; $slot -lt 6; $slot++) {
            $blob = [DecorPacker]::RenderProceduralSlot($t.Id, $slot, $slotSizes[$slot])
            $allBlobs.Add($blob)
        }
    }

    if ($bgPath) {
        $bgBmp = [System.Drawing.Bitmap]::FromFile($bgPath)
        try {
            $bgBlob = [DecorPacker]::EncodeJpeg($bgBmp, 1440, 810, 78)
            $allBlobs.Add($bgBlob)
        } finally {
            $bgBmp.Dispose()
        }
    } elseif ($hasExisting -and $existingPack[$tIdx].Length -gt 6 -and $null -ne $existingPack[$tIdx][6] -and $existingPack[$tIdx][6].Length -gt 0) {
        $allBlobs.Add($existingPack[$tIdx][6])
    } else {
        $allBlobs.Add([byte[]]@())
    }

    # Slot 7: ActionOrb (256x256 RGBA PNG) — 2x3 cell matches canonical theme order 0..=5.
    if ($null -ne $orbsBmp) {
        $orbRc = $cellCoords[$tIdx]
        $orbBlob = [DecorPacker]::ExtractCellFromSheet($orbsBmp, $orbRc[0], $orbRc[1], "green", 256)
        $allBlobs.Add($orbBlob)
    } else {
        $allBlobs.Add([DecorPacker]::RenderProceduralActionOrb($t.Id, 256))
    }
}
} finally {
    if ($null -ne $orbsBmp) { $orbsBmp.Dispose() }
}

# Binary format SCDEC001:
#   [0..8]   magic "SCDEC001"
#   [8..12]  u32 theme_count (6)
#   [12..16] u32 slots_per_theme (8)
#   [16..]   table of (theme_count * slots_per_theme) entries: (u32 offset, u32 length)
#   [payload] concatenated PNG / JPEG bytes
$themeCount = $themes.Count
$slotsPerTheme = 8
$headerSize = 16 + ($themeCount * $slotsPerTheme * 8)

$outDir = Split-Path -Parent $OutPath
if (!(Test-Path $outDir)) { New-Item -ItemType Directory -Path $outDir -Force | Out-Null }

$fs = [System.IO.File]::Create($OutPath)
$bw = New-Object System.IO.BinaryWriter($fs)
try {
    $bw.Write([System.Text.Encoding]::ASCII.GetBytes("SCDEC001"))
    $bw.Write([uint32]$themeCount)
    $bw.Write([uint32]$slotsPerTheme)

    $offset = [uint32]$headerSize
    for ($i = 0; $i -lt $allBlobs.Count; $i++) {
        $len = [uint32]$allBlobs[$i].Length
        $bw.Write($offset)
        $bw.Write($len)
        $offset += $len
    }
    for ($i = 0; $i -lt $allBlobs.Count; $i++) {
        if ($allBlobs[$i].Length -gt 0) {
            $bw.Write($allBlobs[$i])
        }
    }
} finally {
    $bw.Dispose()
    $fs.Dispose()
}

$finalSize = (Get-Item $OutPath).Length
Write-Host ("SUCCESS: Wrote {0} ({1:N2} MB, {2} blobs)" -f $OutPath, ($finalSize / 1MB), $allBlobs.Count)
