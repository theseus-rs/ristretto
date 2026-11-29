import java.lang.reflect.Field;
import sun.misc.Unsafe;
import support.*;
public class Test {
    public static int preparedInits;
    public static void main(String[] args) throws Exception {
        int statics = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        int consts = statics | ClassBuilder.ACC_FINAL;
        ClassBuilder cb = ClassBuilder.of("PreparedDefaults");
        cb.withField(statics, "rawInt", "I")
          .withField(statics, "rawLong", "J")
          .withField(statics, "rawDouble", "D")
          .withField(statics, "rawRef", "Ljava/lang/String;")
          .withConstantField(consts, "constInt", "I", cb.cp().integer(9876))
          .withConstantField(consts, "constStr", "Ljava/lang/String;", cb.cp().string("cv"))
          .withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 3, 0, c -> c
              .sipush(55).putstatic("PreparedDefaults", "rawInt", "I")
              .lconst(99L).putstatic("PreparedDefaults", "rawLong", "J")
              .dconst(2.5d).putstatic("PreparedDefaults", "rawDouble", "D")
              .ldcString("init").putstatic("PreparedDefaults", "rawRef", "Ljava/lang/String;")
              .getstatic("Test", "preparedInits", "I").iconst(1).iadd().putstatic("Test", "preparedInits", "I")
              .returnVoid());
        Class<?> cls = new MemoryLoader().define("PreparedDefaults", cb.build());
        Field uf = Unsafe.class.getDeclaredField("theUnsafe");
        uf.setAccessible(true);
        Unsafe u = (Unsafe) uf.get(null);
        Field rawInt = cls.getDeclaredField("rawInt");
        Field rawLong = cls.getDeclaredField("rawLong");
        Field rawDouble = cls.getDeclaredField("rawDouble");
        Field rawRef = cls.getDeclaredField("rawRef");
        if (u.getInt(u.staticFieldBase(rawInt), u.staticFieldOffset(rawInt)) != 0
                || u.getLong(u.staticFieldBase(rawLong), u.staticFieldOffset(rawLong)) != 0L
                || Double.doubleToRawLongBits(u.getDouble(u.staticFieldBase(rawDouble), u.staticFieldOffset(rawDouble))) != 0L
                || u.getObject(u.staticFieldBase(rawRef), u.staticFieldOffset(rawRef)) != null
                || preparedInits != 0) {
            throw new AssertionError("defaults mismatch");
        }
        if (cls.getDeclaredField("constInt").getInt(null) != 9876
                || !"cv".equals(cls.getDeclaredField("constStr").get(null))
                || rawInt.getInt(null) != 55 || rawLong.getLong(null) != 99L
                || rawDouble.getDouble(null) != 2.5d || !"init".equals(rawRef.get(null))
                || preparedInits != 1) {
            throw new AssertionError("initialized mismatch");
        }
        System.out.println("JVMS.5.4.2.DEFAULTS passed");
    }
}
