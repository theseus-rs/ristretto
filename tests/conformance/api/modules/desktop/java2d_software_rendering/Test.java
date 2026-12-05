import java.awt.AlphaComposite;
import java.awt.Color;
import java.awt.Composite;
import java.awt.Graphics2D;
import java.awt.Polygon;
import java.awt.Rectangle;
import java.awt.RenderingHints;
import java.awt.geom.AffineTransform;
import java.awt.geom.Area;
import java.awt.geom.GeneralPath;
import java.awt.image.BufferedImage;

public class Test {
    private static void assertChannelNear(String label, int actual, int expected, int tol) {
        if (Math.abs(actual - expected) > tol) {
            throw new AssertionError(label + ": expected " + expected + " +/- " + tol + ", got " + actual);
        }
    }

    private static void assertArgbNear(String label, int actual, int expected, int tol) {
        assertChannelNear(label + ".A", (actual >>> 24) & 0xFF, (expected >>> 24) & 0xFF, tol);
        assertChannelNear(label + ".R", (actual >>> 16) & 0xFF, (expected >>> 16) & 0xFF, tol);
        assertChannelNear(label + ".G", (actual >>> 8) & 0xFF, (expected >>> 8) & 0xFF, tol);
        assertChannelNear(label + ".B", actual & 0xFF, expected & 0xFF, tol);
    }

    private static void checkCustomCompositeTransform() {
        BufferedImage source = new BufferedImage(8, 6, BufferedImage.TYPE_INT_ARGB);
        for (int y = 0; y < source.getHeight(); y++) {
            for (int x = 0; x < source.getWidth(); x++) source.setRGB(x, y, 0xff123400 | (x + 8 * y));
        }
        BufferedImage dest = new BufferedImage(22, 12, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = dest.createGraphics();
        int background = 0xff394857;
        Area clip = new Area(new Rectangle(4, 2, 16, 8));
        clip.subtract(new Area(new Rectangle(10, 4, 2, 4)));
        Composite delegate = (src, dst, hints) -> AlphaComposite.Src.createContext(src, dst, hints);
        try {
            g.setColor(new Color(background));
            g.fillRect(0, 0, dest.getWidth(), dest.getHeight());
            g.setClip(clip);
            g.setComposite(delegate);
            g.setRenderingHint(RenderingHints.KEY_INTERPOLATION, RenderingHints.VALUE_INTERPOLATION_NEAREST_NEIGHBOR);
            g.drawImage(source, new AffineTransform(1, 0, 0.5, 1, 6, 3), null);
        } finally {
            g.dispose();
        }
        for (int y = 0; y < dest.getHeight(); y++) {
            for (int x = 0; x < dest.getWidth(); x++) {
                int sy = y - 3;
                int sx = (int) Math.floor(x + 0.5 - 6 - (sy + 0.5) * 0.5);
                boolean present = clip.contains(x + 0.5, y + 0.5) && sx >= 0 && sx < 8 && sy >= 0 && sy < 6;
                int expected = present ? source.getRGB(sx, sy) : background;
                assertArgbNear("custom transform " + x + "," + y, dest.getRGB(x, y), expected, 0);
            }
        }
    }

    private static void checkStrokedSubpaths() {
        BufferedImage image = new BufferedImage(40, 40, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = image.createGraphics();
        g.setRenderingHint(RenderingHints.KEY_ANTIALIASING, RenderingHints.VALUE_ANTIALIAS_OFF);
        g.setComposite(AlphaComposite.Src);
        g.setColor(Color.MAGENTA);
        g.translate(2, 3);
        g.clipRect(0, 0, 30, 28);
        GeneralPath path = new GeneralPath();
        path.moveTo(-4, 2);
        path.lineTo(10, 2);
        path.lineTo(10, 8);
        path.lineTo(0, 8);
        path.closePath();
        path.moveTo(2, 18);
        path.quadTo(8, 6, 14, 18);
        path.curveTo(18, 26, 24, 26, 28, 18);
        path.lineTo(35, 18);
        g.draw(path);
        g.dispose();
        int ink = Color.MAGENTA.getRGB();
        assertArgbNear("stroke-clip-inside", image.getRGB(2, 5), ink, 0);
        assertArgbNear("stroke-clip-outside", image.getRGB(1, 5), 0, 0);
        assertArgbNear("stroke-closed-edge", image.getRGB(12, 8), ink, 0);
        assertArgbNear("stroke-unfilled-interior", image.getRGB(7, 8), 0, 0);
        assertArgbNear("stroke-open-end", image.getRGB(31, 21), ink, 0);
        assertArgbNear("stroke-clipped-end", image.getRGB(32, 21), 0, 0);
        // The extrema are at t=1/2. Adjacent rasterizers can choose either side of a pixel boundary.
        for (int[] apex : new int[][] {{10, 15}, {23, 27}}) {
            boolean drawn = false;
            for (int dy = -1; dy <= 1; dy++) {
                drawn |= image.getRGB(apex[0], apex[1] + dy) == ink;
            }
            if (!drawn) throw new AssertionError("missing curve at " + apex[0] + "," + apex[1]);
        }
        assertArgbNear("stroke-subpaths-disjoint", image.getRGB(8, 13), 0, 0);
    }

    public static void main(String[] args) {
        // 1. Solid fillRect, drawRect, drawLine, and clip region on TYPE_INT_ARGB
        BufferedImage img = new BufferedImage(32, 32, BufferedImage.TYPE_INT_ARGB);
        Graphics2D g = img.createGraphics();
        g.setComposite(AlphaComposite.Src);
        g.setColor(new Color(0, 0, 255, 255));
        g.fillRect(0, 0, 32, 32);

        g.setClip(new Rectangle(4, 4, 10, 10));
        g.setColor(new Color(255, 0, 0, 255));
        g.fillRect(0, 0, 32, 32);
        assertArgbNear("clipped-inside", img.getRGB(5, 5), 0xFFFF0000, 0);
        assertArgbNear("clipped-outside", img.getRGB(2, 2), 0xFF0000FF, 0);
        g.setClip(null);

        // 2. AlphaComposite.SRC_OVER 50% green over blue
        g.setComposite(AlphaComposite.getInstance(AlphaComposite.SRC_OVER, 0.5f));
        g.setColor(new Color(0, 255, 0, 255));
        g.fillRect(16, 0, 16, 16);
        assertArgbNear("src-over-half", img.getRGB(20, 8), 0xFF008080, 2);

        // 3. AlphaComposite.Clear
        g.setComposite(AlphaComposite.Clear);
        g.fillRect(0, 20, 8, 8);
        assertArgbNear("clear", img.getRGB(4, 24), 0x00000000, 0);

        // 4. drawRect and drawLine
        g.setComposite(AlphaComposite.Src);
        g.setColor(Color.WHITE);
        g.drawRect(2, 20, 5, 5);
        assertArgbNear("drawRect-corner", img.getRGB(2, 20), 0xFFFFFFFF, 0);
        assertArgbNear("drawRect-interior", img.getRGB(4, 22), 0x00000000, 0);

        g.setColor(Color.YELLOW);
        g.drawLine(10, 20, 20, 30);
        assertArgbNear("drawLine-mid", img.getRGB(15, 25), 0xFFFFFF00, 0);

        // 5. Polygon and GeneralPath (EVEN_ODD hole check via ShapeSpanIterator / FillPath)
        g.setColor(new Color(0, 200, 0, 255));
        Polygon tri = new Polygon(new int[]{22, 30, 22}, new int[]{20, 20, 30}, 3);
        g.fillPolygon(tri);
        assertArgbNear("poly-inside", img.getRGB(24, 22), 0xFF00C800, 0);

        BufferedImage pathImg = new BufferedImage(24, 24, BufferedImage.TYPE_INT_ARGB);
        Graphics2D pg = pathImg.createGraphics();
        GeneralPath gp = new GeneralPath(GeneralPath.WIND_EVEN_ODD);
        gp.moveTo(2, 2);
        gp.lineTo(22, 2);
        gp.lineTo(22, 22);
        gp.lineTo(2, 22);
        gp.closePath();
        gp.moveTo(8, 8);
        gp.lineTo(16, 8);
        gp.lineTo(16, 16);
        gp.lineTo(8, 16);
        gp.closePath();
        pg.setColor(Color.MAGENTA);
        pg.fill(gp);
        pg.dispose();
        assertArgbNear("evenodd-ring", pathImg.getRGB(4, 4), 0xFFFF00FF, 0);
        assertArgbNear("evenodd-hole", pathImg.getRGB(12, 12), 0x00000000, 0);

        // 6. XOR mode roundtrip (drawing twice restores original pixel)
        int beforeXor = img.getRGB(1, 1);
        g.setXORMode(Color.BLACK);
        g.setColor(Color.WHITE);
        g.fillRect(0, 0, 3, 3);
        int duringXor = img.getRGB(1, 1);
        if (duringXor == beforeXor) {
            throw new AssertionError("XOR mode did not modify pixel");
        }
        g.fillRect(0, 0, 3, 3);
        assertArgbNear("xor-restore", img.getRGB(1, 1), beforeXor, 0);
        g.setPaintMode();

        // 7. Blit, BlitBg, ScaledBlit, rotated drawImage, and overlapping copyArea
        BufferedImage sprite = new BufferedImage(4, 4, BufferedImage.TYPE_INT_ARGB);
        Graphics2D sg = sprite.createGraphics();
        sg.setComposite(AlphaComposite.Src);
        sg.setColor(new Color(200, 100, 50, 255));
        sg.fillRect(0, 0, 4, 4);
        sg.dispose();

        BufferedImage dst = new BufferedImage(20, 20, BufferedImage.TYPE_3BYTE_BGR);
        Graphics2D dg = dst.createGraphics();
        dg.drawImage(sprite, 2, 2, null);
        assertArgbNear("blit-3byte-bgr", dst.getRGB(3, 3), 0xFFC86432, 0);

        dg.drawImage(sprite, 8, 2, 16, 10, 0, 0, 4, 4, null);
        assertArgbNear("scaled-blit", dst.getRGB(12, 6), 0xFFC86432, 0);

        AffineTransform rot = AffineTransform.getTranslateInstance(10, 12);
        rot.rotate(Math.PI / 2.0);
        dg.drawImage(sprite, rot, null);
        assertArgbNear("xform-blit", dst.getRGB(8, 14), 0xFFC86432, 0);

        dg.copyArea(2, 2, 4, 4, 2, 2);
        assertArgbNear("copyArea-overlap", dst.getRGB(5, 5), 0xFFC86432, 0);
        dg.dispose();

        // 8. Additional BufferedImage types: TYPE_BYTE_GRAY, TYPE_USHORT_565_RGB, TYPE_4BYTE_ABGR
        int[] types = {
            BufferedImage.TYPE_INT_RGB,
            BufferedImage.TYPE_4BYTE_ABGR,
            BufferedImage.TYPE_BYTE_GRAY,
            BufferedImage.TYPE_USHORT_565_RGB
        };
        for (int t : types) {
            BufferedImage bi = new BufferedImage(8, 8, t);
            Graphics2D bg = bi.createGraphics();
            bg.setColor(Color.WHITE);
            bg.fillRect(0, 0, 8, 8);
            bg.dispose();
            assertArgbNear("type-" + t, bi.getRGB(4, 4), 0xFFFFFFFF, 8);
        }

        g.dispose();
        checkStrokedSubpaths();
        checkCustomCompositeTransform();
        System.out.println("JAVA2D_SOFTWARE_RENDERING_OK");
    }
}
