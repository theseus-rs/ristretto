import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Store long in locals [0,1], overwrite local 1 with int, then read long from [0,1] -> VerifyError!
        ClassBuilder cb = ClassBuilder.of("OverlapLocal")
            .withMethod(9, "bad", "()J", 2, 2, c -> c
                .lconst(1L).lstore(0)
                .iconst(42).istore(1)
                .lload(0).lreturn());
        try {
            Class<?> cls = new MemoryLoader().define("OverlapLocal", cb.build());
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("overwritten upper half of wide local allowed");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw new AssertionError(e.getCause());
        }
        System.out.println("JVMS.2.6.1.OVERLAP passed");
    }
}
