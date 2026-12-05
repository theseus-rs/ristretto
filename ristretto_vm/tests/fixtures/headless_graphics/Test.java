import java.awt.AlphaComposite;
import java.awt.BasicStroke;
import java.awt.Color;
import java.awt.Font;
import java.awt.FontMetrics;
import java.awt.GradientPaint;
import java.awt.Graphics2D;
import java.awt.GraphicsEnvironment;
import java.awt.Image;
import java.awt.RenderingHints;
import java.awt.Shape;
import java.awt.Toolkit;
import java.awt.color.ColorSpace;
import java.awt.color.ICC_Profile;
import java.awt.font.FontRenderContext;
import java.awt.font.TextAttribute;
import java.awt.font.TextLayout;
import java.awt.geom.AffineTransform;
import java.awt.geom.Area;
import java.awt.geom.CubicCurve2D;
import java.awt.geom.Ellipse2D;
import java.awt.geom.GeneralPath;
import java.awt.geom.Path2D;
import java.awt.geom.Rectangle2D;
import java.awt.image.AffineTransformOp;
import java.awt.image.BufferedImage;
import java.awt.image.ByteLookupTable;
import java.awt.image.ColorConvertOp;
import java.awt.image.ConvolveOp;
import java.awt.image.ImageObserver;
import java.awt.image.Kernel;
import java.awt.image.LookupOp;
import java.awt.image.PixelGrabber;
import java.io.ByteArrayOutputStream;
import java.text.AttributedString;
import java.util.Arrays;
import javax.imageio.ImageIO;

public class Test {
    private static void assertTrue(boolean cond, String msg) {
        if (!cond) {
            throw new AssertionError(msg);
        }
    }

    private static void assertNear(int actual, int expected, int tol, String label) {
        if (Math.abs(actual - expected) > tol) {
            throw new AssertionError(label + ": expected " + expected + " +/- " + tol + ", got " + actual);
        }
    }

    public static int runSystemFontDiscoveryAndText() {
        GraphicsEnvironment ge = GraphicsEnvironment.getLocalGraphicsEnvironment();
        String[] families = ge.getAvailableFontFamilyNames();
        assertTrue(families != null && families.length > 0, "no font families discovered");

        BufferedImage img = new BufferedImage(260, 80, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = img.createGraphics();
        try {
            g.setColor(Color.WHITE);
            g.fillRect(0, 0, 260, 80);

            Font font = new Font(Font.SANS_SERIF, Font.PLAIN, 22);
            g.setFont(font);
            FontMetrics fm = g.getFontMetrics();
            int width = fm.stringWidth("Ristretto 2026");
            assertTrue(width > 0, "expected positive stringWidth, got " + width);
            assertTrue(fm.getHeight() > 0, "expected positive font height");

            g.setRenderingHint(RenderingHints.KEY_TEXT_ANTIALIASING, RenderingHints.VALUE_TEXT_ANTIALIAS_ON);
            g.setColor(Color.BLACK);
            g.drawString("Ristretto 2026", 10, 32);

            AttributedString as = new AttributedString("Headless Layout");
            as.addAttribute(TextAttribute.FONT, font);
            FontRenderContext frc = g.getFontRenderContext();
            TextLayout layout = new TextLayout(as.getIterator(), frc);
            assertTrue(layout.getAdvance() > 0.0f, "expected positive TextLayout advance");
            Shape outline = layout.getOutline(AffineTransform.getTranslateInstance(10, 62));
            Rectangle2D outlineBounds = outline.getBounds2D();
            assertTrue(outlineBounds != null, "outline bounds should be non-null");

            g.setRenderingHint(RenderingHints.KEY_TEXT_ANTIALIASING, RenderingHints.VALUE_TEXT_ANTIALIAS_LCD_HRGB);
            layout.draw(g, 10.0f, 62.0f);
        } finally {
            g.dispose();
        }

        int nonWhite = 0;
        for (int y = 0; y < img.getHeight(); y++) {
            for (int x = 0; x < img.getWidth(); x++) {
                if ((img.getRGB(x, y) & 0x00FFFFFF) != 0x00FFFFFF) {
                    nonWhite++;
                }
            }
        }
        assertTrue(nonWhite > 0, "expected rendered text pixels from system/logical font");
        return families.length;
    }

    public static void runToolkitGifAndJpegDecoders() throws Exception {
        BufferedImage src = new BufferedImage(16, 16, BufferedImage.TYPE_INT_RGB);
        Graphics2D g = src.createGraphics();
        g.setColor(new Color(220, 40, 30));
        g.fillRect(0, 0, 8, 16);
        g.setColor(new Color(30, 60, 210));
        g.fillRect(8, 0, 8, 16);
        g.dispose();

        ByteArrayOutputStream gifOut = new ByteArrayOutputStream();
        assertTrue(ImageIO.write(src, "gif", gifOut), "GIF encode failed");
        byte[] gifBytes = gifOut.toByteArray();

        ByteArrayOutputStream jpgOut = new ByteArrayOutputStream();
        assertTrue(ImageIO.write(src, "jpeg", jpgOut), "JPEG encode failed");
        byte[] jpgBytes = jpgOut.toByteArray();

        Toolkit toolkit = Toolkit.getDefaultToolkit();

        // GIF via Toolkit.createImage -> GifImageDecoder -> PixelGrabber
        Image gifImg = toolkit.createImage(gifBytes);
        int[] gifPixels = new int[16 * 16];
        PixelGrabber gifGrabber = new PixelGrabber(gifImg, 0, 0, 16, 16, gifPixels, 0, 16);
        assertTrue(gifGrabber.grabPixels(5000), "GIF PixelGrabber failed");
        assertTrue(gifGrabber.getWidth() == 16 && gifGrabber.getHeight() == 16, "GIF dimensions mismatch");
        int gifLeft = gifPixels[8 * 16 + 3];
        int gifRight = gifPixels[8 * 16 + 12];
        assertNear((gifLeft >>> 16) & 0xFF, 220, 20, "GIF left red");
        assertNear(gifRight & 0xFF, 210, 20, "GIF right blue");

        // JPEG via Toolkit.createImage -> JPEGImageDecoder -> PixelGrabber
        Image jpgImg = toolkit.createImage(jpgBytes);
        int[] jpgPixels = new int[16 * 16];
        PixelGrabber jpgGrabber = new PixelGrabber(jpgImg, 0, 0, 16, 16, jpgPixels, 0, 16);
        assertTrue(jpgGrabber.grabPixels(5000), "JPEG PixelGrabber failed");
        assertTrue(jpgGrabber.getWidth() == 16 && jpgGrabber.getHeight() == 16, "JPEG dimensions mismatch");
        int jpgLeft = jpgPixels[8 * 16 + 3];
        int jpgRight = jpgPixels[8 * 16 + 12];
        assertNear((jpgLeft >>> 16) & 0xFF, 220, 45, "JPEG left red");
        assertNear(jpgRight & 0xFF, 210, 45, "JPEG right blue");

        // Render ToolkitImage onto a BufferedImage to exercise ImageRepresentation
        BufferedImage dst = new BufferedImage(16, 16, BufferedImage.TYPE_INT_ARGB);
        Graphics2D dg = dst.createGraphics();
        final boolean[] done = new boolean[]{false};
        ImageObserver obs = new ImageObserver() {
            @Override
            public boolean imageUpdate(Image img, int infoflags, int x, int y, int w, int h) {
                if ((infoflags & (ALLBITS | FRAMEBITS | ERROR | ABORT)) != 0) {
                    synchronized (done) {
                        done[0] = true;
                        done.notifyAll();
                    }
                    return false;
                }
                return true;
            }
        };
        if (!dg.drawImage(gifImg, 0, 0, obs)) {
            synchronized (done) {
                long deadline = System.currentTimeMillis() + 5000L;
                while (!done[0] && System.currentTimeMillis() < deadline) {
                    done.wait(50L);
                }
            }
            dg.drawImage(gifImg, 0, 0, null);
        }
        dg.dispose();
        int drawnLeft = dst.getRGB(3, 8);
        assertNear((drawnLeft >>> 16) & 0xFF, 220, 25, "ImageRepresentation drawn left red");
    }

    public static void runImagingAndColorManagement() {
        BufferedImage src = new BufferedImage(20, 20, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = src.createGraphics();
        g.setColor(new Color(40, 120, 200, 255));
        g.fillRect(0, 0, 20, 20);
        g.dispose();

        // ConvolveOp
        float[] box = new float[9];
        Arrays.fill(box, 1.0f / 9.0f);
        ConvolveOp blur = new ConvolveOp(new Kernel(3, 3, box), ConvolveOp.EDGE_NO_OP, null);
        BufferedImage blurred = blur.filter(src, null);
        int bp = blurred.getRGB(10, 10);
        assertNear((bp >>> 16) & 0xFF, 40, 5, "blur R");
        assertNear((bp >>> 8) & 0xFF, 120, 5, "blur G");
        assertNear(bp & 0xFF, 200, 5, "blur B");

        // AffineTransformOp
        AffineTransformOp scale = new AffineTransformOp(
            AffineTransform.getScaleInstance(2.0, 2.0),
            AffineTransformOp.TYPE_BILINEAR
        );
        BufferedImage scaled = scale.filter(src, null);
        assertTrue(scaled.getWidth() == 40 && scaled.getHeight() == 40, "scaled dimensions mismatch");
        assertNear(scaled.getRGB(20, 20) & 0xFF, 200, 5, "scaled B");

        // LookupOp (invert RGB)
        byte[] inv = new byte[256];
        for (int i = 0; i < 256; i++) {
            inv[i] = (byte) (255 - i);
        }
        byte[] alphaId = new byte[256];
        for (int i = 0; i < 256; i++) {
            alphaId[i] = (byte) i;
        }
        LookupOp invert = new LookupOp(new ByteLookupTable(0, new byte[][]{inv, inv, inv, alphaId}), null);
        BufferedImage inverted = invert.filter(src, null);
        int ip = inverted.getRGB(10, 10);
        assertNear((ip >>> 16) & 0xFF, 215, 2, "invert R");
        assertNear((ip >>> 8) & 0xFF, 135, 2, "invert G");
        assertNear(ip & 0xFF, 55, 2, "invert B");

        // ColorSpace & ColorConvertOp across all 5 standard ICC profiles
        int[] csIds = {
            ColorSpace.CS_sRGB,
            ColorSpace.CS_LINEAR_RGB,
            ColorSpace.CS_GRAY,
            ColorSpace.CS_CIEXYZ,
            ColorSpace.CS_PYCC
        };
        for (int id : csIds) {
            ICC_Profile profile = ICC_Profile.getInstance(id);
            byte[] raw = profile.getData();
            assertTrue(raw != null && raw.length >= 128, "invalid ICC profile for " + id);
        }
        ColorSpace gray = ColorSpace.getInstance(ColorSpace.CS_GRAY);
        ColorConvertOp toGray = new ColorConvertOp(gray, null);
        BufferedImage grayImg = toGray.filter(src, null);
        int gp = grayImg.getRGB(10, 10);
        int gr = (gp >>> 16) & 0xFF;
        int gg = (gp >>> 8) & 0xFF;
        int gb = gp & 0xFF;
        assertTrue(gr == gg && gg == gb && gr > 80 && gr < 160, "unexpected gray pixel: 0x" + Integer.toHexString(gp));
    }

    public static void runSoftwareRenderingPipeline() {
        int[] types = {
            BufferedImage.TYPE_INT_ARGB,
            BufferedImage.TYPE_INT_RGB,
            BufferedImage.TYPE_4BYTE_ABGR,
            BufferedImage.TYPE_3BYTE_BGR,
            BufferedImage.TYPE_BYTE_GRAY,
            BufferedImage.TYPE_USHORT_565_RGB
        };
        for (int type : types) {
            BufferedImage img = new BufferedImage(32, 32, type);
            Graphics2D g = img.createGraphics();
            g.setColor(new Color(180, 90, 45));
            g.fillRect(0, 0, 32, 32);
            g.dispose();
            int px = img.getRGB(16, 16);
            assertTrue((px & 0x00FFFFFF) != 0, "blank pixel for BufferedImage type " + type);
        }

        // ShapeSpanIterator winding rules + Area clip + AA cubic stroke + composites
        BufferedImage canvas = new BufferedImage(80, 80, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = canvas.createGraphics();
        g.setRenderingHint(RenderingHints.KEY_ANTIALIASING, RenderingHints.VALUE_ANTIALIAS_ON);
        g.setColor(Color.WHITE);
        g.fillRect(0, 0, 80, 80);

        // Even-odd nested squares leave a hole in the center
        GeneralPath evenOdd = new GeneralPath(Path2D.WIND_EVEN_ODD);
        evenOdd.append(new Rectangle2D.Double(10, 10, 60, 60), false);
        evenOdd.append(new Rectangle2D.Double(25, 25, 30, 30), false);
        g.setPaint(new GradientPaint(10, 10, Color.RED, 70, 70, Color.BLUE));
        g.fill(evenOdd);
        assertNear((canvas.getRGB(40, 40) >>> 16) & 0xFF, 255, 2, "even-odd center hole should stay white");
        assertTrue((canvas.getRGB(15, 15) & 0x00FFFFFF) != 0x00FFFFFF, "even-odd ring should be painted");

        // Circular Area clip + dashed cubic curve
        Area clip = new Area(new Ellipse2D.Double(15, 15, 50, 50));
        g.setClip(clip);
        g.setComposite(AlphaComposite.getInstance(AlphaComposite.SRC_OVER, 0.75f));
        g.setColor(Color.GREEN);
        g.setStroke(new BasicStroke(3.0f, BasicStroke.CAP_ROUND, BasicStroke.JOIN_ROUND, 10.0f, new float[]{6.0f, 3.0f}, 0.0f));
        g.draw(new CubicCurve2D.Double(5, 40, 25, 5, 55, 75, 75, 40));

        // XORComposite roundtrip
        g.setClip(null);
        g.setXORMode(Color.WHITE);
        g.setColor(Color.BLACK);
        int beforeXor = canvas.getRGB(5, 5);
        g.fillRect(0, 0, 8, 8);
        int afterOneXor = canvas.getRGB(5, 5);
        assertTrue(afterOneXor != beforeXor, "XOR mode should toggle pixel");
        g.fillRect(0, 0, 8, 8);
        assertTrue(canvas.getRGB(5, 5) == beforeXor, "second XOR should restore pixel");
        g.dispose();
    }
}
