# Run with Windows PowerShell. The crop and radius describe the temporary screenshot.
$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;

public static class SlipstreamIcons {
    // Measured from the straight edges and the points where they meet the arcs.
    const int Left = 54, Top = 40, Width = 514, Height = 470, Radius = 87;
    const int Inset = (Width - Height) / 2;
    static readonly int[] Sizes = {16, 20, 24, 32, 40, 48, 64, 256};
    static readonly string[] TrayDpi = {"100%", "125%", "150%", "200%"};

    static double Distance(double x, double y) {
        double dx = Math.Abs(x - Width / 2.0) - (Width / 2.0 - Radius);
        double dy = Math.Abs(y - Height / 2.0) - (Height / 2.0 - Radius);
        return Math.Sqrt(Math.Pow(Math.Max(0, dx), 2) + Math.Pow(Math.Max(0, dy), 2))
            + Math.Min(0, Math.Max(dx, dy)) - Radius;
    }

    static Bitmap Crop(Bitmap source) {
        var result = new Bitmap(Width, Width);
        for (int y = 0; y < Height; y++) {
            for (int x = 0; x < Width; x++) {
                double distance = Distance(x + 0.5, y + 0.5);
                if (distance > 1) continue;
                int covered = 64;
                if (distance > -1) {
                    covered = 0;
                    for (int sy = 0; sy < 8; sy++)
                        for (int sx = 0; sx < 8; sx++)
                            if (Distance(x + (sx + 0.5) / 8, y + (sy + 0.5) / 8) <= 0)
                                covered++;
                }
                if (covered == 0) continue;

                // Pull edge colors from inside the badge to remove the black screenshot matte.
                int sampleX = x, sampleY = y;
                while (Distance(sampleX + 0.5, sampleY + 0.5) > -2) {
                    if (Math.Abs(sampleX + 0.5 - Width / 2.0) > Width / 2.0 - Radius)
                        sampleX += sampleX < Width / 2 ? 1 : -1;
                    if (Math.Abs(sampleY + 0.5 - Height / 2.0) > Height / 2.0 - Radius)
                        sampleY += sampleY < Height / 2 ? 1 : -1;
                }
                result.SetPixel(x, y + Inset, Color.FromArgb((covered * 255 + 32) / 64,
                    source.GetPixel(Left + sampleX, Top + sampleY)));
            }
        }
        return result;
    }

    static Bitmap Resize(Bitmap source, int size, Rectangle destination) {
        var result = new Bitmap(size, size);
        using (Graphics graphics = Graphics.FromImage(result)) {
            graphics.InterpolationMode = InterpolationMode.HighQualityBicubic;
            graphics.PixelOffsetMode = PixelOffsetMode.Half;
            graphics.DrawImage(source, destination);
        }
        return result;
    }

    static void SaveForeground(Bitmap source, string directory) {
        // Only the mark is inside this crop. Its dark silhouette separates from the blue channel.
        var bounds = new Rectangle(131, 101, 360, 348);
        using (var mark = new Bitmap(bounds.Width, bounds.Height)) {
            for (int y = 0; y < mark.Height; y++) {
                for (int x = 0; x < mark.Width; x++) {
                    int blue = source.GetPixel(bounds.X + x, bounds.Y + y).B;
                    int alpha = Math.Max(0, Math.Min(255, (205 - blue) * 255 / 180));
                    mark.SetPixel(x, y, Color.FromArgb(alpha, 0, 0, 0));
                }
            }
            // Center the mark inside the adaptive icon's circular safe area.
            using (var foreground = Resize(mark, 432, new Rectangle(124, 127, 184, 178)))
                foreground.Save(Path.Combine(directory, "slipstream-foreground-432.png"), ImageFormat.Png);
        }
    }

    static byte[] EncodeIconFrame(Bitmap frame) {
        int size = frame.Width;
        using (var stream = new MemoryStream())
        using (var writer = new BinaryWriter(stream)) {
            if (size == 256) {
                frame.Save(stream, ImageFormat.Png);
                return stream.ToArray();
            }
            writer.Write(40); // BITMAPINFOHEADER
            writer.Write(size);
            writer.Write(size * 2); // Color bitmap plus AND mask
            writer.Write((ushort)1);
            writer.Write((ushort)32);
            writer.Write(new byte[24]);
            for (int y = size - 1; y >= 0; y--) {
                for (int x = 0; x < size; x++) {
                    Color pixel = frame.GetPixel(x, y);
                    writer.Write(pixel.ToArgb()); // BGRA in little-endian order
                }
            }
            int stride = ((size + 31) / 32) * 4;
            for (int y = size - 1; y >= 0; y--) {
                var maskRow = new byte[stride];
                for (int x = 0; x < size; x++)
                    if (frame.GetPixel(x, y).A == 0)
                        maskRow[x / 8] |= (byte)(0x80 >> (x % 8));
                writer.Write(maskRow);
            }
            return stream.ToArray();
        }
    }

    static void SaveIco(Bitmap[] frames, string directory) {
        using (var writer = new BinaryWriter(File.Create(Path.Combine(directory, "slipstream.ico")))) {
            writer.Write((ushort)0);
            writer.Write((ushort)1);
            writer.Write((ushort)frames.Length);
            int offset = 6 + 16 * frames.Length;
            var entries = new byte[frames.Length][];
            for (int i = 0; i < frames.Length; i++) {
                entries[i] = EncodeIconFrame(frames[i]);
                byte dimension = (byte)(frames[i].Width % 256);
                writer.Write(dimension);
                writer.Write(dimension);
                writer.Write((ushort)0);
                writer.Write((ushort)1);
                writer.Write((ushort)32);
                writer.Write(entries[i].Length);
                writer.Write(offset);
                offset += entries[i].Length;
            }
            foreach (byte[] entry in entries) writer.Write(entry);
        }
    }

    static void SaveContactSheet(Bitmap[] frames, string directory) {
        const int Column = 72;
        using (var sheet = new Bitmap(800, 550))
        using (var graphics = Graphics.FromImage(sheet))
        using (var font = new Font("Segoe UI", 11)) {
            graphics.Clear(Color.FromArgb(25, 25, 28));
            graphics.TextRenderingHint = System.Drawing.Text.TextRenderingHint.AntiAliasGridFit;
            graphics.DrawString("Windows ICO at native pixel sizes", font, Brushes.White, 16, 12);
            for (int i = 0; i < frames.Length; i++) {
                int size = frames[i].Width;
                graphics.DrawString(size + " px", font, Brushes.White, (size == 256 ? 628 : i * Column + 16), 43);
                int x = size == 256 ? sheet.Width - size - 16 : i * Column + (Column - size) / 2;
                graphics.DrawImageUnscaled(frames[i], x, 72);
            }
            graphics.DrawString("Tray at native pixel sizes (top) and 3x zoom (bottom)", font, Brushes.White, 16, 340);
            graphics.InterpolationMode = InterpolationMode.NearestNeighbor;
            graphics.PixelOffsetMode = PixelOffsetMode.Half;
            for (int i = 0; i < TrayDpi.Length; i++) {
                int center = 65 + i * 130;
                int size = frames[i].Width;
                graphics.DrawString(TrayDpi[i] + " / " + size + " px", font, Brushes.White, center - 46, 373);
                graphics.DrawImageUnscaled(frames[i], center - size / 2, 400);
                graphics.DrawImage(frames[i], center - size * 3 / 2, 444, size * 3, size * 3);
            }
            sheet.Save(Path.Combine(directory, "slipstream-icon-contact-sheet.png"), ImageFormat.Png);
        }
    }

    public static void Run(string directory) {
        using (var source = new Bitmap(Path.Combine(directory, "slipstream-logo-source.png")))
        using (var cropped = Crop(source))
        using (var master = Resize(cropped, 1024, new Rectangle(0, 0, 1024, 1024))) {
            master.Save(Path.Combine(directory, "slipstream-icon-1024.png"), ImageFormat.Png);
            SaveForeground(source, directory);
            var frames = new Bitmap[Sizes.Length];
            try {
                for (int i = 0; i < Sizes.Length; i++) {
                    int size = Sizes[i];
                    frames[i] = Resize(cropped, size, new Rectangle(0, 0, size, size));
                }
                frames[6].Save(Path.Combine(directory, "slipstream-icon-64.png"), ImageFormat.Png);
                SaveIco(frames, directory);
                SaveContactSheet(frames, directory);
            } finally {
                foreach (Bitmap frame in frames)
                    if (frame != null) frame.Dispose();
            }
        }
    }
}
'@

[SlipstreamIcons]::Run($PSScriptRoot)
