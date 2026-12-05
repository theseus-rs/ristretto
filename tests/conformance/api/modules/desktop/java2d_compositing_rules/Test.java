import java.awt.AlphaComposite;
import java.awt.Color;
import java.awt.Graphics2D;
import java.awt.image.BufferedImage;

public class Test {
    // Source and destination weights from the AlphaComposite Porter-Duff equations.
    static double[] weights(int rule, double s, double d) {
        switch (rule) {
            case AlphaComposite.CLEAR: return new double[] {0, 0};
            case AlphaComposite.SRC: return new double[] {1, 0};
            case AlphaComposite.DST: return new double[] {0, 1};
            case AlphaComposite.SRC_OVER: return new double[] {1, 1-s};
            case AlphaComposite.DST_OVER: return new double[] {1-d, 1};
            case AlphaComposite.SRC_IN: return new double[] {d, 0};
            case AlphaComposite.DST_IN: return new double[] {0, s};
            case AlphaComposite.SRC_OUT: return new double[] {1-d, 0};
            case AlphaComposite.DST_OUT: return new double[] {0, 1-s};
            case AlphaComposite.SRC_ATOP: return new double[] {d, 1-s};
            case AlphaComposite.DST_ATOP: return new double[] {1-d, s};
            case AlphaComposite.XOR: return new double[] {1-d, 1-s};
            default: throw new AssertionError(rule);
        }
    }

    static void checkComposites(int type) {
        BufferedImage img = new BufferedImage(3, 2, type);
        Graphics2D g = img.createGraphics();
        try {
            int[] alphas = {0, 128, 255};
            for (int rule = AlphaComposite.CLEAR; rule <= AlphaComposite.XOR; rule++) {
                for (int src : alphas) for (int dst : alphas) for (float extra : new float[] {0.5f, 1.0f}) {
                    img.setRGB(1, 0, dst << 24 | 0xff);
                    g.setColor(new Color(255, 0, 0, src));
                    g.setComposite(AlphaComposite.getInstance(rule, extra));
                    g.fillRect(1, 0, 1, 1);
                    double s = src * (double) extra / 255, d = dst / 255.0;
                    double[] factors = weights(rule, s, d);
                    // Compare premultiplied values to avoid amplifying 8-bit rounding at low alpha.
                    double red = s * factors[0] * 255, blue = d * factors[1] * 255;
                    int argb = img.getRGB(1, 0), a = argb >>> 24;
                    if (Math.abs(a-red-blue) > 2 || Math.abs(((argb >>> 16) & 255) * a / 255.0-red) > 2
                            || Math.abs((argb & 255) * a / 255.0-blue) > 2 || (argb & 0xff00) != 0) {
                        throw new AssertionError("type=" + type + " rule=" + rule + " src=" + src + " dst=" + dst
                                + " extra=" + extra + " argb=" + Integer.toHexString(argb));
                    }
                }
            }
        } finally { g.dispose(); }
    }

    static void checkSubimageBlit(int type) {
        BufferedImage backing = new BufferedImage(12, 5, type);
        BufferedImage child = backing.getSubimage(3, 1, 7, 3);
        Graphics2D cg = child.createGraphics();
        try {
            cg.setColor(Color.WHITE);
            cg.fillRect(1, 1, 4, 1);
        } finally { cg.dispose(); }
        BufferedImage copy = new BufferedImage(8, 4, BufferedImage.TYPE_INT_RGB);
        Graphics2D g = copy.createGraphics();
        try { g.drawImage(child, 1, 0, null); } finally { g.dispose(); }
        for (int y = 0; y < backing.getHeight(); y++) for (int x = 0; x < backing.getWidth(); x++) {
            int color = y == 2 && x >= 4 && x < 8 ? 0xffffff : 0;
            if ((backing.getRGB(x, y) & 0xffffff) != color) throw new AssertionError("backing " + type);
        }
        for (int y = 0; y < copy.getHeight(); y++) for (int x = 0; x < copy.getWidth(); x++) {
            int color = y == 1 && x >= 2 && x < 6 ? 0xffffff : 0;
            if ((copy.getRGB(x, y) & 0xffffff) != color) throw new AssertionError("blit " + type);
        }
    }

    public static void main(String[] args) {
        checkComposites(BufferedImage.TYPE_INT_ARGB);
        checkComposites(BufferedImage.TYPE_INT_ARGB_PRE);
        for (int type = BufferedImage.TYPE_INT_RGB; type <= BufferedImage.TYPE_BYTE_INDEXED; type++) {
            checkSubimageBlit(type);
        }
        System.out.println("compositing rules and translated blits passed");
    }
}
