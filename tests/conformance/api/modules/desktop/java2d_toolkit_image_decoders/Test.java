import java.awt.Image;
import java.awt.Toolkit;
import java.awt.image.BufferedImage;
import java.awt.image.ImageObserver;
import java.awt.image.IndexColorModel;
import java.awt.image.PixelGrabber;
import java.io.ByteArrayOutputStream;
import java.util.Arrays;
import javax.imageio.IIOImage;
import javax.imageio.ImageIO;
import javax.imageio.ImageWriteParam;
import javax.imageio.ImageWriter;
import javax.imageio.stream.ImageOutputStream;

public class Test {
    private static int[] decode(BufferedImage input, String format, boolean progressive) throws Exception {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        ImageWriter writer = ImageIO.getImageWritersByFormatName(format).next();
        try (ImageOutputStream out = ImageIO.createImageOutputStream(bytes)) {
            writer.setOutput(out);
            ImageWriteParam parameters = writer.getDefaultWriteParam();
            parameters.setProgressiveMode(progressive ? ImageWriteParam.MODE_DEFAULT : ImageWriteParam.MODE_DISABLED);
            writer.write(null, new IIOImage(input, null, null), parameters);
        } finally {
            writer.dispose();
        }
        Image image = Toolkit.getDefaultToolkit().createImage(bytes.toByteArray());
        PixelGrabber grabber = new PixelGrabber(image, 0, 0, -1, -1, true);
        try {
            if (!grabber.grabPixels(30000) || (grabber.getStatus() & ImageObserver.ERROR) != 0) {
                throw new AssertionError(format + " decoder status " + grabber.getStatus());
            }
            if (grabber.getWidth() != input.getWidth() || grabber.getHeight() != input.getHeight()) {
                throw new AssertionError("decoder changed image dimensions");
            }
            return (int[]) grabber.getPixels();
        } finally {
            image.flush();
        }
    }

    private static void gif(boolean interlaced, int width, int height) throws Exception {
        byte[] red = {0, -1, 0, 0};
        byte[] green = {0, 0, -1, 0};
        byte[] blue = {0, 0, 0, -1};
        IndexColorModel palette = new IndexColorModel(2, 4, red, green, blue, 0);
        BufferedImage input = new BufferedImage(width, height, BufferedImage.TYPE_BYTE_INDEXED, palette);
        int state = 0x1839;
        for (int y = 0; y < height; y++) {
            for (int x = 0; x < width; x++) {
                state = state * 1664525 + 1013904223;
                input.getRaster().setSample(x, y, 0, state >>> 30);
            }
        }
        int[] expected = input.getRGB(0, 0, width, height, null, 0, width);
        if (!Arrays.equals(expected, decode(input, "gif", interlaced))) {
            throw new AssertionError("palette, transparency or GIF row order changed");
        }
    }

    private static void jpeg(int kind, boolean progressive) throws Exception {
        int width = 32, height = 16;
        BufferedImage input = new BufferedImage(width, height, kind);
        int left = kind == BufferedImage.TYPE_BYTE_GRAY ? 0 : 0x1848c0;
        int right = kind == BufferedImage.TYPE_BYTE_GRAY ? 0xffffff : 0xe09820;
        for (int y = 0; y < height; y++) {
            for (int x = 0; x < width; x++) input.setRGB(x, y, x < width / 2 ? left : right);
        }
        int[] pixels = decode(input, "jpeg", progressive);
        for (int x : new int[]{4, 26}) {
            int expected = x < width / 2 ? left : right;
            int actual = pixels[width * 8 + x];
            if ((actual >>> 24) != 255) throw new AssertionError("JPEG lost opacity");
            for (int shift : new int[]{0, 8, 16}) {
                if (Math.abs(((expected >>> shift) & 255) - ((actual >>> shift) & 255)) > 6) {
                    throw new AssertionError("JPEG color mismatch at " + x + ": " + Integer.toHexString(actual));
                }
            }
        }
    }

    public static void main(String[] args) throws Exception {
        for (boolean progressive : new boolean[]{false, true}) {
            // A literal completes the first single-pixel row. The larger image grows
            // the LZW dictionary across code widths and compressed data sub-blocks.
            gif(progressive, 1, 17);
            gif(progressive, 97, 67);
            jpeg(BufferedImage.TYPE_INT_RGB, progressive);
            jpeg(BufferedImage.TYPE_BYTE_GRAY, progressive);
        }
        System.out.println("Toolkit image decoders passed");
    }
}
