import java.lang.reflect.Field;
import sun.misc.Unsafe;
import support.*;
public class Test {
    public static int inits;
    public static void main(String[] args) throws Exception {
        int statics = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("PreparedOnly")
            .withField(statics, "v", "I")
            .withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 2, 0,
                c -> c.bipush(77).putstatic("PreparedOnly", "v", "I")
                      .getstatic("Test", "inits", "I").iconst(1).iadd().putstatic("Test", "inits", "I").returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("PreparedOnly", bytes);
        Field f = Unsafe.class.getDeclaredField("theUnsafe");
        f.setAccessible(true);
        Unsafe u = (Unsafe) f.get(null);
        Field v = cls.getDeclaredField("v");
        if (u.getInt(u.staticFieldBase(v), u.staticFieldOffset(v)) != 0 || inits != 0) {
            throw new AssertionError("prepared default not 0");
        }
        if (v.getInt(null) != 77 || inits != 1) throw new AssertionError("post-init value");
        System.out.println("JVMS.5.4.2 passed");
    }
}
