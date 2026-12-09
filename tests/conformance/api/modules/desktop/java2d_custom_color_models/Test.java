import java.awt.AlphaComposite;
import java.awt.Graphics2D;
import java.awt.Image;
import java.awt.Point;
import java.awt.Toolkit;
import java.awt.Transparency;
import java.awt.color.ColorSpace;
import java.awt.image.BufferedImage;
import java.awt.image.ColorModel;
import java.awt.image.ComponentColorModel;
import java.awt.image.DataBuffer;
import java.awt.image.DataBufferByte;
import java.awt.image.DirectColorModel;
import java.awt.image.ImageConsumer;
import java.awt.image.IndexColorModel;
import java.awt.image.MemoryImageSource;
import java.awt.image.Raster;
import java.awt.image.WritableRaster;

public class Test {
    private static final int RED = 0xffff0000;
    private static final int GREEN = 0xff00ff00;
    private static final int BLUE = 0xff0000ff;

    private static void check(int expected, int actual, String operation) {
        if (expected != actual) throw new AssertionError(operation + ": expected "
                + Integer.toHexString(expected) + ", got " + Integer.toHexString(actual));
    }

    private static void draw(BufferedImage dest, BufferedImage src, int x, int y) {
        Graphics2D g = dest.createGraphics();
        try {
            g.setComposite(AlphaComposite.Src);
            g.drawImage(src, x, y, null);
        } finally {
            g.dispose();
        }
    }

    private static void checkBlit(BufferedImage dest) {
        BufferedImage src = new BufferedImage(2, 2, BufferedImage.TYPE_INT_ARGB);
        src.setRGB(0, 0, RED);
        src.setRGB(1, 0, GREEN);
        src.setRGB(0, 1, BLUE);
        src.setRGB(1, 1, 0);
        draw(dest, src, 1, 0);
        BufferedImage copy = new BufferedImage(dest.getWidth(), dest.getHeight(), BufferedImage.TYPE_INT_ARGB);
        draw(copy, dest, 0, 0);
        for (int y = 0; y < src.getHeight(); y++) {
            for (int x = 0; x < src.getWidth(); x++) {
                check(src.getRGB(x, y), copy.getRGB(1 + x, y), "blit through custom color model");
            }
        }
    }

    private static void checkPalette(int bits, int storage) {
        int[] palette = {0, RED, GREEN, BLUE};
        IndexColorModel cm = new IndexColorModel(bits, palette.length, palette, 0, true, 0, storage);
        WritableRaster raster = storage == DataBuffer.TYPE_BYTE
                ? Raster.createPackedRaster(storage, 8, 2, 1, bits, new Point())
                : Raster.createInterleavedRaster(storage, 8, 2, 1, new Point());
        BufferedImage image = new BufferedImage(cm, raster, false, null);
        for (int y = 0; y < 2; y++) {
            for (int x = 0; x < 8; x++) raster.setSample(x, y, 0, 3);
        }
        checkBlit(image);
        check(3, raster.getSample(0, 0, 0), "left adjacent index");
        check(3, raster.getSample(3, 0, 0), "right adjacent index");
        check(1, raster.getSample(1, 0, 0), "red index");
        check(2, raster.getSample(2, 0, 0), "green index");
        check(0, raster.getSample(2, 1, 0), "transparent index");
    }

    private static void checkInterleavedBands(boolean alpha, boolean premultiplied) {
        int[] bands = alpha ? new int[]{2, 0, 3, 1} : new int[]{1, 2, 0};
        int pixelStride = bands.length, rowStride = 6 * pixelStride + 3;
        byte[] bytes = new byte[4 * rowStride];
        java.util.Arrays.fill(bytes, (byte) 53);
        DataBufferByte buffer = new DataBufferByte(bytes, bytes.length);
        WritableRaster raster = Raster.createInterleavedRaster(buffer, 6, 4, rowStride, pixelStride, bands, new Point());
        ColorModel model = new ComponentColorModel(ColorSpace.getInstance(ColorSpace.CS_sRGB), alpha, premultiplied,
                alpha ? Transparency.TRANSLUCENT : Transparency.OPAQUE, DataBuffer.TYPE_BYTE);
        BufferedImage parent = new BufferedImage(model, raster, premultiplied, null);
        BufferedImage view = parent.getSubimage(2, 1, 2, 2);
        BufferedImage src = new BufferedImage(2, 2, BufferedImage.TYPE_INT_ARGB);
        int[] colors = {RED, alpha ? 0x8000ff00 : GREEN, BLUE, -1};
        src.setRGB(0, 0, 2, 2, colors, 0, 2);
        draw(view, src, 0, 0);
        BufferedImage result = new BufferedImage(2, 2, BufferedImage.TYPE_INT_ARGB);
        draw(result, view, 0, 0);
        boolean[] written = new boolean[bytes.length];
        for (int y = 0; y < 2; y++) {
            for (int x = 0; x < 2; x++) {
                int expected = colors[2 * y + x];
                check(expected, result.getRGB(x, y), "subimage read");
                check(expected, parent.getRGB(x + 2, y + 1), "subimage write");
                for (int band : bands) written[(y + 1) * rowStride + (x + 2) * pixelStride + band] = true;
            }
        }
        for (int i = 0; i < bytes.length; i++) {
            if (!written[i]) check(53, bytes[i] & 255, "unmodified padding and adjacent pixels");
        }
    }

    private static IndexColorModel bytePalette(int... colors) {
        return new IndexColorModel(8, colors.length, colors, 0, true, -1, DataBuffer.TYPE_BYTE);
    }

    private static void checkFrame(Image image, int... colors) {
        BufferedImage frame = new BufferedImage(3, 2, BufferedImage.TYPE_INT_ARGB);
        Graphics2D graphics = frame.createGraphics();
        try {
            graphics.setComposite(AlphaComposite.Src);
            graphics.drawImage(image, 0, 0, null);
        } finally {
            graphics.dispose();
        }
        for (int i = 0; i < colors.length; i++) {
            int actual = frame.getRGB(i % 3, i / 3);
            // A fully transparent pixel may retain its source RGB on some pipelines.
            check(colors[i], (actual >>> 24) == 0 ? 0 : actual, "animated pixel " + i);
        }
    }

    private static void checkAnimatedPalette() {
        MemoryImageSource source = new MemoryImageSource(3, 2, bytePalette(RED, GREEN),
                new byte[] {0, 1, 0, 1, 0, 1}, 0, 3);
        source.setAnimated(true);
        Toolkit toolkit = Toolkit.getDefaultToolkit();
        Image image = toolkit.createImage(source);
        try {
            toolkit.prepareImage(image, -1, -1, null);
            checkFrame(image, RED, GREEN, RED, GREEN, RED, GREEN);
            byte[] pixels = {9, 0, 2, 2, 9, 1, 0, 1, 9};
            source.newPixels(pixels, bytePalette(BLUE, 0, RED), 5, -4);
            checkFrame(image, 0, BLUE, 0, BLUE, RED, RED);
            source.newPixels(pixels, bytePalette(0x8000ff00, BLUE, RED), 1, 4);
            checkFrame(image, 0x8000ff00, RED, RED, BLUE, 0x8000ff00, BLUE);
        } finally {
            source.setAnimated(false);
            image.flush();
        }
    }

    private static void checkIndexedUpdateToRgbImage() {
        // A producer may announce a new color model after delivering the first true-color block.
        int[] background = {RED, RED, RED, RED, RED, RED};
        int[] palette = new int[256];
        palette[200] = GREEN;
        palette[255] = BLUE;
        IndexColorModel announced = bytePalette(palette);
        palette[200] = BLUE;
        palette[255] = GREEN;
        IndexColorModel changed = bytePalette(palette);
        MemoryImageSource source = new MemoryImageSource(3, 2, background, 0, 3) {
            @Override
            public void startProduction(ImageConsumer consumer) {
                ColorModel rgb = ColorModel.getRGBdefault();
                consumer.setDimensions(3, 2);
                consumer.setColorModel(rgb);
                consumer.setPixels(0, 0, 3, 2, rgb, background, 0, 3);
                consumer.setColorModel(announced);
                byte[] pixels = {0, (byte) 255, (byte) 200, 0, (byte) 200, (byte) 255};
                consumer.setPixels(1, 0, 2, 2, announced, pixels, 1, 3);
                consumer.setPixels(1, 1, 1, 1, changed, pixels, 1, 1);
                consumer.imageComplete(ImageConsumer.STATICIMAGEDONE);
            }
        };
        Toolkit toolkit = Toolkit.getDefaultToolkit();
        Image image = toolkit.createImage(source);
        try {
            toolkit.prepareImage(image, -1, -1, null);
            checkFrame(image, RED, BLUE, GREEN, RED, GREEN, BLUE);
        } finally {
            image.flush();
        }
    }

    private static int packedValue(Object elements) {
        return elements instanceof short[] ? ((short[]) elements)[0] & 0xffff : ((int[]) elements)[0];
    }

    private static void checkPackedAlpha(DirectColorModel model) {
        BufferedImage dest = new BufferedImage(model, model.createCompatibleWritableRaster(4, 1),
                model.isAlphaPremultiplied(), null);
        BufferedImage source = new BufferedImage(2, 1, BufferedImage.TYPE_INT_ARGB);
        int[] colors = {0x55ff00ff, 0xaa93b875};
        for (int x = 0; x < colors.length; x++) source.setRGB(x, 0, colors[x]);
        draw(dest, source, 1, 0);
        BufferedImage copy = new BufferedImage(4, 1, BufferedImage.TYPE_INT_ARGB);
        draw(copy, dest, 0, 0);
        for (int x = 0; x < colors.length; x++) {
            int expected = packedValue(model.getDataElements(colors[x], null));
            int packed = packedValue(dest.getRaster().getDataElements(x + 1, 0, null));
            check(expected, packed, "packed alpha channel");
            check(model.getRGB(expected), copy.getRGB(x + 1, 0), "packed alpha round trip");
        }
        check(model.getRGB(0), copy.getRGB(0, 0), "untouched packed pixel");
        check(model.getRGB(0), copy.getRGB(3, 0), "untouched packed pixel");
    }

    public static void main(String[] args) {
        checkInterleavedBands(false, false);
        checkInterleavedBands(true, false);
        checkInterleavedBands(true, true);
        checkAnimatedPalette();
        checkIndexedUpdateToRgbImage();
        checkPalette(2, DataBuffer.TYPE_BYTE);
        checkPalette(4, DataBuffer.TYPE_BYTE);
        checkPalette(16, DataBuffer.TYPE_USHORT);
        ColorSpace srgb = ColorSpace.getInstance(ColorSpace.CS_sRGB);
        for (boolean premultiplied : new boolean[] {false, true}) {
            checkPackedAlpha(new DirectColorModel(srgb, 28, 0xff0000, 0xff00, 0xff,
                    0x0f000000, premultiplied, DataBuffer.TYPE_INT));
            checkPackedAlpha(new DirectColorModel(srgb, 32, 0x3ff00000, 0xffc00, 0x3ff,
                    0xc0000000, premultiplied, DataBuffer.TYPE_INT));
            checkPackedAlpha(new DirectColorModel(srgb, 16, 0x000f, 0x00f0, 0x0f00,
                    0xf000, premultiplied, DataBuffer.TYPE_USHORT));
        }
        checkPackedAlpha(new DirectColorModel(srgb, 16, 0x001f, 0x07e0, 0xf800,
                0, false, DataBuffer.TYPE_USHORT));
        DirectColorModel[] models = {
            new DirectColorModel(srgb, 16, 0x0f00, 0x00f0, 0x000f, 0xf000, false, DataBuffer.TYPE_USHORT),
            new DirectColorModel(srgb, 32, 0x000003ff, 0x000ffc00, 0x3ff00000, 0xc0000000, false, DataBuffer.TYPE_INT)
        };
        for (DirectColorModel cm : models) {
            BufferedImage image = new BufferedImage(cm, cm.createCompatibleWritableRaster(4, 2), false, null);
            checkBlit(image);
            check(0, image.getRGB(0, 1), "transparent border");
        }
    }
}
