import java.awt.AlphaComposite;
import java.awt.Color;
import java.awt.Graphics2D;
import java.awt.image.BufferedImage;
import java.awt.image.IndexColorModel;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        checkComposites();
        for (int type = BufferedImage.TYPE_INT_RGB; type <= BufferedImage.TYPE_BYTE_INDEXED; type++) {
            byte[] colors = {0, (byte) 255};
            BufferedImage parent = type == BufferedImage.TYPE_BYTE_INDEXED
                    ? new BufferedImage(9, 7, type, new IndexColorModel(8, 2, colors, colors, colors))
                    : new BufferedImage(9, 7, type);
            BufferedImage view = parent.getSubimage(2, 1, 5, 4);
            BufferedImage source = new BufferedImage(3, 2, BufferedImage.TYPE_INT_ARGB_PRE);
            for (int y = 0; y < 2; y++) {
                for (int x = 0; x < 3; x++) source.setRGB(x, y, Color.WHITE.getRGB());
            }
            int background = parent.getRGB(0, 0);
            Graphics2D g = view.createGraphics();
            try {
                g.setComposite(AlphaComposite.Src);
                g.setClip(2, 1, 2, 2);
                g.drawImage(source, 1, 1, null);
            } finally {
                g.dispose();
            }
            for (int y = 0; y < 7; y++) {
                for (int x = 0; x < 9; x++) {
                    int expected = x >= 4 && x < 6 && y >= 2 && y < 4 ? Color.WHITE.getRGB() : background;
                    Checks.assertEquals(expected, parent.getRGB(x, y), "clipped pixel for image type " + type);
                }
            }
        }
        System.out.println("composites and raster views passed");
    }

    private static void checkComposites() {
        int red = Color.RED.getRGB(), blue = Color.BLUE.getRGB();
        int[][] rules = {
            {AlphaComposite.CLEAR, 0, 0}, {AlphaComposite.SRC, red, red}, {AlphaComposite.DST, blue, 0},
            {AlphaComposite.SRC_OVER, red, red}, {AlphaComposite.DST_OVER, blue, red},
            {AlphaComposite.SRC_IN, red, 0}, {AlphaComposite.DST_IN, blue, 0},
            {AlphaComposite.SRC_OUT, 0, red}, {AlphaComposite.DST_OUT, 0, 0},
            {AlphaComposite.SRC_ATOP, red, 0}, {AlphaComposite.DST_ATOP, blue, red},
            {AlphaComposite.XOR, 0, red}
        };
        for (int type : new int[]{BufferedImage.TYPE_INT_ARGB, BufferedImage.TYPE_INT_ARGB_PRE,
                BufferedImage.TYPE_4BYTE_ABGR, BufferedImage.TYPE_4BYTE_ABGR_PRE}) {
            for (int[] rule : rules) {
                BufferedImage image = new BufferedImage(2, 1, type);
                image.setRGB(0, 0, blue);
                Graphics2D g = image.createGraphics();
                try {
                    g.setComposite(AlphaComposite.getInstance(rule[0]));
                    g.setColor(Color.RED);
                    g.fillRect(0, 0, 2, 1);
                } finally {
                    g.dispose();
                }
                Checks.assertEquals(rule[1], image.getRGB(0, 0), "opaque destination, rule " + rule[0]);
                Checks.assertEquals(rule[2], image.getRGB(1, 0), "transparent destination, rule " + rule[0]);
            }
        }
    }
}
