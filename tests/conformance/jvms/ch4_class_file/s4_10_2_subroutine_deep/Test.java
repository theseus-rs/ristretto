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
        for (String catchType : new String[] {"java/lang/ArithmeticException", null}) {
            checkHandlerInSubroutine(catchType);
        }
        System.out.println("JVMS.4.10.2.SUBROUTINE_DEEP passed");
    }

    private static void checkHandlerInSubroutine(String catchType) throws Exception {
        ClassBuilder cb = ClassBuilder.of("SubroutineWithHandler").majorVersion(49);
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "compute", "(I)I", 2, 3, c -> {
            CodeBuilder.Label sub = c.newLabel(), start = c.newLabel(), end = c.newLabel(), handler = c.newLabel();
            CodeBuilder.Label done = c.newLabel();
            c.iconst(0).istore(1).jsrW(sub).jsr(sub).iload(1).ireturn();
            c.label(sub).astore(2);
            c.label(start).bipush(12).iload(0).idiv().label(end).iload(1).iadd().istore(1).gotoLabel(done);
            c.label(handler).pop().iinc(1, 3).label(done).ret(2);
            c.tryCatch(start, end, handler, catchType);
        });
        Class<?> cls = new MemoryLoader().define("SubroutineWithHandler", cb.build());
        java.lang.reflect.Method compute = cls.getMethod("compute", int.class);
        Checks.assertEquals(((Integer) compute.invoke(null, 3)).intValue(), 8, "normal return from both call sites");
        Checks.assertEquals(((Integer) compute.invoke(null, 0)).intValue(), 6, "handler returns to both call sites");
    }
}
