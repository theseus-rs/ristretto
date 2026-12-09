public class Test {
    static {
        System.loadLibrary("jni_obj");
    }

    public interface Marker {}
    public static abstract class AbstractBase {}
    public static class Box implements Marker {
        public int value = 999;
        public String label = "default";

        public Box(int value, String label) {
            this.value = value;
            this.label = label;
        }
    }

    private static native Object allocRaw(Class<?> cls) throws InstantiationException;
    private static native Box createViaNewObject(Class<?> cls, int v, String s);
    private static native Box createViaNewObjectV(Class<?> cls, int v, String s);
    private static native Box createViaNewObjectA(Class<?> cls, int v, String s);
    private static native Class<?> objectClassOf(Object o);
    private static native boolean isInstance(Object o, Class<?> cls);

    public static void main(String[] args) throws Exception {
        Box raw = (Box) allocRaw(Box.class);
        System.out.println("ALLOC_RAW:" + raw.value + ":" + raw.label);

        Box b1 = createViaNewObject(Box.class, 10, "varargs");
        Box b2 = createViaNewObjectV(Box.class, 20, "valist");
        Box b3 = createViaNewObjectA(Box.class, 30, "jvalue");
        System.out.println("NEW:" + b1.value + ":" + b1.label);
        System.out.println("NEW_V:" + b2.value + ":" + b2.label);
        System.out.println("NEW_A:" + b3.value + ":" + b3.label);

        System.out.println("OBJ_CLASS:" + objectClassOf(b1).getName());
        System.out.println("INST_BOX:" + isInstance(b1, Box.class));
        System.out.println("INST_MARKER:" + isInstance(b1, Marker.class));
        System.out.println("INST_STRING:" + isInstance(b1, String.class));
        System.out.println("INST_NULL:" + isInstance(null, Box.class));

        try {
            allocRaw(AbstractBase.class);
            System.out.println("ALLOC_ABSTRACT:UNEXPECTED_OK");
        } catch (InstantiationException e) {
            System.out.println("ALLOC_ABSTRACT:INSTANTIATION_EX");
        }
        try {
            allocRaw(Marker.class);
            System.out.println("ALLOC_IFACE:UNEXPECTED_OK");
        } catch (InstantiationException e) {
            System.out.println("ALLOC_IFACE:INSTANTIATION_EX");
        }
    }
}
