import java.awt.Color;
import java.awt.color.ColorSpace;
import java.awt.color.ICC_ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.Graphics2D;
import java.awt.geom.AffineTransform;
import java.awt.image.AffineTransformOp;
import java.awt.image.BufferedImage;
import java.awt.image.ByteLookupTable;
import java.awt.image.ConvolveOp;
import java.awt.image.DataBuffer;
import java.awt.image.Kernel;
import java.awt.image.LookupOp;
import java.awt.image.Raster;
import java.awt.image.WritableRaster;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.util.Arrays;
import java.util.Iterator;
import javax.imageio.ImageIO;
import javax.imageio.ImageReadParam;
import javax.imageio.ImageReader;
import javax.imageio.ImageTypeSpecifier;
import javax.imageio.stream.ImageInputStream;

public class Test {
    private static void assertNear(String label, int actual, int expected, int tol) {
        if (Math.abs(actual - expected) > tol) {
            throw new AssertionError(label + ": expected " + expected + " +/- " + tol + ", got " + actual);
        }
    }

    private static void checkEmbeddedJpegProfile(byte[] jpeg, BufferedImage baseline) throws Exception {
        ICC_Profile profile = ICC_Profile.getInstance(ColorSpace.CS_LINEAR_RGB);
        byte[] data = profile.getData();
        int split = data.length / 2;
        // Keep JFIF as the first marker and insert two APP2 profile segments immediately after it.
        if ((jpeg[3] & 255) != 0xe0) throw new AssertionError("missing JFIF marker");
        int pos = 4 + ((jpeg[4] & 255) << 8) + (jpeg[5] & 255);
        for (int[] sequence : new int[][] {{1, 2}, {2, 1}}) {
            ByteArrayOutputStream buffer = new ByteArrayOutputStream();
            DataOutputStream out = new DataOutputStream(buffer);
            out.write(jpeg, 0, pos);
            for (int index : sequence) {
                int start = index == 1 ? 0 : split;
                int size = index == 1 ? split : data.length - split;
                out.writeShort(0xffe2);
                out.writeShort(16 + size);
                out.writeBytes("ICC_PROFILE");
                out.writeByte(0);
                out.writeByte(index);
                out.writeByte(2);
                out.write(data, start, size);
            }
            out.write(jpeg, pos, jpeg.length - pos);
            ImageReader reader = ImageIO.getImageReadersByFormatName("jpeg").next();
            try (ImageInputStream input = ImageIO.createImageInputStream(new ByteArrayInputStream(buffer.toByteArray()))) {
                reader.setInput(input);
                Iterator<ImageTypeSpecifier> types = reader.getImageTypes(0);
                ImageTypeSpecifier embedded = null;
                while (types.hasNext()) {
                    ImageTypeSpecifier type = types.next();
                    ColorSpace space = type.getColorModel().getColorSpace();
                    if (space instanceof ICC_ColorSpace && space.getType() == ColorSpace.TYPE_RGB) {
                        ICC_Profile candidate = ((ICC_ColorSpace) space).getProfile();
                        if (Arrays.equals(profile.getData(ICC_Profile.icSigRedTRCTag), candidate.getData(ICC_Profile.icSigRedTRCTag))
                                && Arrays.equals(profile.getData(ICC_Profile.icSigRedColorantTag), candidate.getData(ICC_Profile.icSigRedColorantTag))) {
                            embedded = type;
                            break;
                        }
                    }
                }
                if (embedded == null) throw new AssertionError("missing embedded RGB profile");
                ImageReadParam param = reader.getDefaultReadParam();
                param.setDestination(embedded.createBufferedImage(baseline.getWidth(), baseline.getHeight()));
                BufferedImage decoded = reader.read(0, param);
                int rgb = baseline.getRGB(3, 3);
                float[] encoded = new Color(rgb).getRGBColorComponents(null);
                float[] expected = ColorSpace.getInstance(ColorSpace.CS_LINEAR_RGB).toRGB(encoded);
                int actual = decoded.getRGB(3, 3);
                for (int band = 0; band < 3; band++) {
                    assertNear("embedded JPEG channel", (actual >>> (16 - 8 * band)) & 255,
                            Math.round(255 * expected[band]), 4);
                }
            } finally {
                reader.dispose();
            }
        }
    }

    private static void checkRasterFilters(int dataType) {
        WritableRaster src = Raster.createInterleavedRaster(dataType, 7, 5, 3, null);
        int scale = dataType == DataBuffer.TYPE_USHORT ? 257 : 1;
        for (int y = 0; y < 5; y++) {
            for (int x = 0; x < 7; x++) {
                for (int b = 0; b < 3; b++) {
                    src.setSample(x, y, b, (11 * x + 7 * y + 21 * b + 3) * scale);
                }
            }
        }
        Kernel identity = new Kernel(3, 3, new float[]{0, 0, 0, 0, 1, 0, 0, 0, 0});
        for (int edge : new int[]{ConvolveOp.EDGE_NO_OP, ConvolveOp.EDGE_ZERO_FILL}) {
            WritableRaster dst = new ConvolveOp(identity, edge, null).filter(src, null);
            for (int y = 0; y < 5; y++) {
                for (int x = 0; x < 7; x++) {
                    boolean border = x == 0 || y == 0 || x == 6 || y == 4;
                    for (int b = 0; b < 3; b++) {
                        int expected = border && edge == ConvolveOp.EDGE_ZERO_FILL ? 0 : src.getSample(x, y, b);
                        assertNear("convolution raster sample", dst.getSample(x, y, b), expected, 0);
                    }
                }
            }
        }
        for (int interpolation : new int[]{AffineTransformOp.TYPE_NEAREST_NEIGHBOR,
                AffineTransformOp.TYPE_BILINEAR}) {
            WritableRaster dst = new AffineTransformOp(new AffineTransform(), interpolation).filter(src, null);
            for (int b = 0; b < 3; b++) {
                assertNear("affine raster sample", dst.getSample(2, 3, b), src.getSample(2, 3, b), 0);
            }
        }
        if (dataType == DataBuffer.TYPE_BYTE) {
            byte[][] tables = new byte[3][256];
            for (int b = 0; b < 3; b++) {
                for (int i = 0; i < 256; i++) tables[b][i] = (byte) (i ^ (b + 1));
            }
            WritableRaster dst = new LookupOp(new ByteLookupTable(0, tables), null).filter(src, src.createCompatibleWritableRaster());
            for (int b = 0; b < 3; b++) {
                assertNear("lookup raster sample", dst.getSample(2, 3, b), src.getSample(2, 3, b) ^ (b + 1), 0);
            }
        }
    }

    private static void checkPackedRaster(int format) {
        BufferedImage image = new BufferedImage(9, 8, format);
        for (int y = 0; y < 8; y++) {
            for (int x = 0; x < 9; x++) {
                image.setRGB(x, y, 0x80000000 | ((20 * x) << 16) | ((29 * y) << 8) | (11 * (x + y)));
            }
        }
        WritableRaster child = image.getRaster().createWritableChild(2, 1, 5, 5, 0, 0, null);
        Kernel twice = new Kernel(3, 3, new float[]{0, 0, 0, 0, 2, 0, 0, 0, 0});
        WritableRaster doubled = new ConvolveOp(twice, ConvolveOp.EDGE_NO_OP, null).filter(child, null);
        AffineTransform reflect = new AffineTransform(-1, 0, 0, 1, child.getWidth(), 0);
        WritableRaster flipped = new AffineTransformOp(reflect, AffineTransformOp.TYPE_NEAREST_NEIGHBOR)
                .filter(child, null);
        BufferedImage subimage = image.getSubimage(2, 1, 5, 5);
        BufferedImage reflected = new AffineTransformOp(reflect, AffineTransformOp.TYPE_NEAREST_NEIGHBOR)
                .filter(subimage, null);
        for (int y = 0; y < child.getHeight(); y++) {
            for (int x = 0; x < child.getWidth(); x++) {
                if (reflected.getRGB(x, y) != subimage.getRGB(4 - x, y)) {
                    throw new AssertionError("reflected image " + format + " at " + x + "," + y);
                }
                boolean edge = x == 0 || y == 0 || x == 4 || y == 4;
                for (int band = 0; band < child.getNumBands(); band++) {
                    int limit = (1 << child.getSampleModel().getSampleSize(band)) - 1;
                    int sample = child.getSample(x, y, band);
                    assertNear("packed convolution " + format, doubled.getSample(x, y, band),
                            edge ? sample : Math.min(limit, 2 * sample), 0);
                    assertNear("packed affine " + format, flipped.getSample(x, y, band),
                            child.getSample(4 - x, y, band), 0);
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        for (int format : new int[]{BufferedImage.TYPE_INT_RGB, BufferedImage.TYPE_INT_ARGB,
                BufferedImage.TYPE_INT_BGR, BufferedImage.TYPE_USHORT_565_RGB}) {
            checkPackedRaster(format);
        }
        checkRasterFilters(DataBuffer.TYPE_BYTE);
        checkRasterFilters(DataBuffer.TYPE_USHORT);

        // 1. ImagingLib ConvolveOp (3x3 uniform box blur with EDGE_NO_OP & EDGE_ZERO_FILL)
        BufferedImage src = new BufferedImage(12, 12, BufferedImage.TYPE_INT_RGB);
        Graphics2D g = src.createGraphics();
        g.setColor(new Color(90, 150, 210));
        g.fillRect(0, 0, 12, 12);
        g.dispose();

        float[] box = new float[9];
        for (int i = 0; i < 9; i++) {
            box[i] = 1.0f / 9.0f;
        }
        Kernel kernel = new Kernel(3, 3, box);
        ConvolveOp convNoOp = new ConvolveOp(kernel, ConvolveOp.EDGE_NO_OP, null);
        BufferedImage blurred = convNoOp.filter(src, null);
        int center = blurred.getRGB(6, 6);
        assertNear("convolve-center-r", (center >>> 16) & 0xFF, 90, 2);
        assertNear("convolve-center-g", (center >>> 8) & 0xFF, 150, 2);
        assertNear("convolve-center-b", center & 0xFF, 210, 2);
        int borderNoOp = blurred.getRGB(0, 0);
        assertNear("convolve-border-noop-r", (borderNoOp >>> 16) & 0xFF, 90, 2);

        ConvolveOp convZero = new ConvolveOp(kernel, ConvolveOp.EDGE_ZERO_FILL, null);
        BufferedImage zeroEdge = convZero.filter(src, null);
        if ((zeroEdge.getRGB(0, 0) & 0x00FFFFFF) != 0) {
            throw new AssertionError("expected zero border on EDGE_ZERO_FILL");
        }

        // 2. ImagingLib AffineTransformOp (2x scale)
        AffineTransformOp scaleOp = new AffineTransformOp(
            AffineTransform.getScaleInstance(2.0, 2.0),
            AffineTransformOp.TYPE_BILINEAR
        );
        BufferedImage scaled = scaleOp.filter(src, null);
        if (scaled.getWidth() != 24 || scaled.getHeight() != 24) {
            throw new AssertionError("unexpected scaled dimensions: " + scaled.getWidth() + "x" + scaled.getHeight());
        }
        assertNear("xform-r", (scaled.getRGB(10, 10) >>> 16) & 0xFF, 90, 2);

        // 3. ImagingLib LookupOp (byte inversion LUT)
        byte[] invert = new byte[256];
        for (int i = 0; i < 256; i++) {
            invert[i] = (byte) (255 - i);
        }
        LookupOp lookupOp = new LookupOp(new ByteLookupTable(0, invert), null);
        BufferedImage inverted = lookupOp.filter(src, null);
        int invPx = inverted.getRGB(6, 6);
        assertNear("lookup-r", (invPx >>> 16) & 0xFF, 165, 1);
        assertNear("lookup-g", (invPx >>> 8) & 0xFF, 105, 1);
        assertNear("lookup-b", invPx & 0xFF, 45, 1);

        // 4. ImageIO PNG, GIF, and JPEG roundtrips
        BufferedImage sample = new BufferedImage(16, 16, BufferedImage.TYPE_INT_RGB);
        Graphics2D sg = sample.createGraphics();
        sg.setColor(new Color(220, 40, 80));
        sg.fillRect(0, 0, 8, 16);
        sg.setColor(new Color(30, 180, 200));
        sg.fillRect(8, 0, 8, 16);
        sg.dispose();

        for (String fmt : new String[]{"png", "gif", "jpg"}) {
            ByteArrayOutputStream baos = new ByteArrayOutputStream();
            boolean wrote = ImageIO.write(sample, fmt, baos);
            if (!wrote || baos.size() == 0) {
                throw new AssertionError("ImageIO.write failed for " + fmt);
            }
            BufferedImage decoded = ImageIO.read(new ByteArrayInputStream(baos.toByteArray()));
            if (decoded == null || decoded.getWidth() != 16 || decoded.getHeight() != 16) {
                throw new AssertionError("ImageIO.read failed for " + fmt);
            }
            int tol = "jpg".equals(fmt) ? 25 : 2;
            if ("jpg".equals(fmt)) checkEmbeddedJpegProfile(baos.toByteArray(), decoded);
            int left = decoded.getRGB(3, 8);
            int right = decoded.getRGB(12, 8);
            assertNear(fmt + "-left-r", (left >>> 16) & 0xFF, 220, tol);
            assertNear(fmt + "-right-b", right & 0xFF, 200, tol);
        }

        System.out.println("JAVA2D_IMAGING_AND_IMAGEIO_OK");
    }
}
