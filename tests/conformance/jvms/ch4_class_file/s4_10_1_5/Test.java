import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Instance method (JDI)I: local 0=this, locals 1-2=long, locals 3-4=double, local 5=int
        ClassBuilder ok = ClassBuilder.of("InitFrameOk").withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC, "m", "(JDI)I", 3, 6,
                c -> c.lload(1).l2i().dload(3).d2i().iadd().iload(5).iadd().ireturn());
        Object inst = new MemoryLoader().define("InitFrameOk", ok.build()).getConstructor().newInstance();
        if ((Integer) inst.getClass().getMethod("m", long.class, double.class, int.class).invoke(inst, 10L, 20.0, 5) != 35) {
            throw new AssertionError();
        }
        // Reading local 2 (upper half of long parameter) as int -> VerifyError!
        ClassBuilder bad = ClassBuilder.of("InitFrameBad").withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC, "bad", "(J)I", 1, 3, c -> c.iload(2).ireturn());
        try {
            new MemoryLoader().define("InitFrameBad", bad.build()).getConstructor().newInstance();
            throw new AssertionError("reading upper half of long param allowed");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.5 passed");
    }
}
