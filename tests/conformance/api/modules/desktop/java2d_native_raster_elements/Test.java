import java.awt.image.BufferedImage;
import java.awt.image.DataBuffer;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;

public class Test {
    public static void main(String[] args) throws ReflectiveOperationException {
        java.awt.Toolkit.getDefaultToolkit();
        Method createSurface = Class.forName("sun.awt.image.BufImgSurfaceData")
                .getMethod("createData", BufferedImage.class);
        Constructor<?> wrap = Class.forName("sun.awt.image.DataBufferNative")
                .getConstructor(Class.forName("sun.java2d.SurfaceData"), int.class, int.class, int.class);
        for (int kind : new int[]{BufferedImage.TYPE_BYTE_GRAY, BufferedImage.TYPE_USHORT_GRAY,
                BufferedImage.TYPE_INT_ARGB, BufferedImage.TYPE_4BYTE_ABGR, BufferedImage.TYPE_3BYTE_BGR,
                BufferedImage.TYPE_BYTE_BINARY}) {
            BufferedImage parent = new BufferedImage(6, 4, kind);
            DataBuffer storage = parent.getRaster().getDataBuffer();
            for (int i = 0; i < storage.getSize(); i++) storage.setElem(i, i + 1);
            BufferedImage view = parent.getSubimage(1, 1, 3, 2);
            DataBuffer surface = (DataBuffer) wrap.newInstance(createSurface.invoke(null, view),
                    storage.getDataType(), view.getWidth(), view.getHeight());
            int index = 1 + view.getWidth();
            // With a subimage, this index refers to (2, 2) in the parent.
            int original = surface.getElem(index);
            surface.setElem(index, 0x8765abcd);
            StringBuilder changed = new StringBuilder();
            for (int i = 0; i < storage.getSize(); i++) {
                if (storage.getElem(i) != i + 1) {
                    changed.append(" ").append(i).append("=").append(storage.getElem(i));
                }
            }
            System.out.println(kind + " " + original + " " + surface.getElem(index) + changed);
        }
    }
}
