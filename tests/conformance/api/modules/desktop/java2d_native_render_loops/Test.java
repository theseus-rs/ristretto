import java.awt.Color;
import java.awt.Graphics2D;
import java.awt.image.BufferedImage;
import java.lang.reflect.Method;
import java.util.Arrays;

public class Test {
    private static final Class<?> GRAPHICS = type("sun.java2d.SunGraphics2D");
    private static final Class<?> SURFACE = type("sun.java2d.SurfaceData");
    private static final Class<?> LOOPS = type("sun.java2d.loops.RenderLoops");

    private static Class<?> type(String name) {
        try { return Class.forName(name); }
        catch (ClassNotFoundException e) { throw new AssertionError(e); }
    }

    private static void render(String name, BufferedImage image, boolean close) throws Exception {
        Graphics2D g = image.createGraphics();
        try {
            g.setColor(Color.RED);
            g.setClip(2, 3, 13, 11);
            GRAPHICS.getMethod("validatePipe").invoke(g);
            Object surface = GRAPHICS.getField("surfaceData").get(g);
            Object loops = SURFACE.getMethod("getRenderLoops", GRAPHICS).invoke(surface, g);
            String field = Character.toLowerCase(name.charAt(0)) + name.substring(1) + "Loop";
            Object primitive = LOOPS.getField(field).get(loops);
            Class<?> operation = type("sun.java2d.loops." + name);
            if (name.equals("DrawPolygons")) {
                Method draw = operation.getMethod(name, GRAPHICS, SURFACE, int[].class, int[].class,
                        int[].class, int.class, int.class, int.class, boolean.class);
                draw.invoke(primitive, g, surface, new int[]{0, 8, 8, 11, 11, 13}, new int[]{2, 2, 8, 1, 9, 9},
                        new int[]{3, 3}, 2, 1, 2, close);
            } else {
                boolean outline = name.equals("DrawParallelogram");
                Class<?>[] parameters = new Class<?>[outline ? 10 : 8];
                Arrays.fill(parameters, double.class);
                parameters[0] = GRAPHICS;
                parameters[1] = SURFACE;
                Object[] values = {g, surface, 2.0, 4.0, 10.0, 0.0, 2.0, 8.0, 0.25, 0.25};
                operation.getMethod(name, parameters).invoke(primitive, Arrays.copyOf(values, parameters.length));
            }
            for (int y = 0; y < image.getHeight(); y++) {
                StringBuilder line = new StringBuilder();
                for (int x = 0; x < image.getWidth(); x++) {
                    line.append(image.getRGB(x, y) == Color.RED.getRGB() ? '#' : '.');
                }
                System.out.println(line);
            }
        } finally {
            g.dispose();
        }
    }

    private static void clipTile() throws Exception {
        Class<?> region = type("sun.java2d.pipe.Region");
        Class<?> iterator = type("sun.java2d.pipe.RegionIterator");
        Class<?> clipper = type("sun.java2d.pipe.SpanClipRenderer");
        Method rectangle = region.getMethod("getInstanceXYXY", int.class, int.class, int.class, int.class);
        Object left = rectangle.invoke(null, 12, 21, 14, 25);
        Object right = rectangle.invoke(null, 15, 22, 18, 24);
        Object clip = region.getMethod("getUnion", region).invoke(left, right);
        Object renderer = clipper.getConstructor(type("sun.java2d.pipe.CompositePipe")).newInstance(new Object[]{null});
        int offset = 3, stride = 11;
        for (String operation : new String[]{"fillTile", "eraseTile"}) {
            Method method = clipper.getMethod(operation, iterator, byte[].class, int.class, int.class, int[].class);
            int[] band = {10, 20, 17, 26};
            byte[] alpha = new byte[offset + 6 * stride];
            Arrays.fill(alpha, (byte) 91);
            Object spans = region.getMethod("getIterator").invoke(clip);
            method.invoke(renderer, spans, alpha, offset, stride, band);
            if (!Arrays.equals(band, new int[]{12, 21, 17, 25})) {
                throw new AssertionError(operation + " bounds " + Arrays.toString(band));
            }
            for (int y = band[1]; y < band[3]; y++) {
                for (int x = band[0]; x < band[2]; x++) {
                    boolean inside = x < 14 || (x >= 15 && y >= 22 && y < 24);
                    int expected = inside ? (operation.equals("fillTile") ? 255 : 91) : 0;
                    if ((alpha[offset + (y - 20) * stride + x - 10] & 255) != expected) {
                        throw new AssertionError(operation + " alpha at " + x + ", " + y);
                    }
                }
            }
            if (alpha[0] != 91 || alpha[offset + stride - 1] != 91) {
                throw new AssertionError("clip wrote outside tile");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        java.awt.Toolkit.getDefaultToolkit();
        clipTile();
        for (String name : new String[]{"DrawPolygons", "FillParallelogram", "DrawParallelogram"}) {
            System.out.println(name);
            render(name, new BufferedImage(17, 16, BufferedImage.TYPE_INT_RGB), false);
            if (name.equals("DrawPolygons")) {
                System.out.println("closed");
                render(name, new BufferedImage(17, 16, BufferedImage.TYPE_INT_ARGB), true);
            }
        }
    }
}
