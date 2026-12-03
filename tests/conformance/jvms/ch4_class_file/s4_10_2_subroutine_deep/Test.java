import support.*;

public class Test {
    public static void main(String[] args) throws Throwable {
        // Legacy v49 nested jsr/ret subroutine returning through two returnAddress locals.
        byte[] code = new byte[]{
            0x03,                    // 0: iconst_0
            0x3C,                    // 1: istore_1
            (byte) 0xA8, 0x00, 0x07, // 2: jsr +7 -> pc 9 (subOuter)
            0x1B,                    // 5: iload_1
            (byte) 0xAC,             // 6: ireturn
            0x00, 0x00,              // 7-8: nop, nop
            // 9: subOuter
            0x4D,                    // 9: astore_2
            0x1B,                    // 10: iload_1
            0x1A,                    // 11: iload_0
            0x60,                    // 12: iadd
            0x3C,                    // 13: istore_1
            (byte) 0xA8, 0x00, 0x05, // 14: jsr +5 -> pc 19 (subInner)
            (byte) 0xA9, 0x02,       // 17: ret 2
            // 19: subInner
            0x4E,                    // 19: astore_3
            0x1B,                    // 20: iload_1
            0x10, 0x0A,              // 21: bipush 10
            0x60,                    // 23: iadd
            0x3C,                    // 24: istore_1
            (byte) 0xA9, 0x03        // 25: ret 3
        };
        ClassBuilder cb = ClassBuilder.of("NestedSubroutineV49")
            .majorVersion(49)
            .withDefaultConstructor()
            .withMethodRawCode(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "compute", "(I)I", 4, 4, code);

        Class<?> cls = new MemoryLoader().define("NestedSubroutineV49", cb.build());
        java.lang.reflect.Method m = cls.getMethod("compute", int.class);
        for (int i = 0; i < 2000; i++) {
            int res = (Integer) m.invoke(null, i);
            Checks.assertEquals(res, i + 10, "nested jsr/ret result at " + i);
        }
        System.out.println("JVMS.4.10.2.SUBROUTINE_DEEP passed");
    }
}
