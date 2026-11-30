import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // lookupswitch with unsorted keys (10 then 5)
        ClassBuilder cb = ClassBuilder.of("BadLookupSwitch").majorVersion(49);
        cb.withMethod(9, "bad", "(I)V", 1, 1, c -> {
            CodeBuilder.Label def = c.newLabel();
            c.iload(0).lookupswitch(def, new int[]{10, 5}, new CodeBuilder.Label[]{def, def}).label(def).returnVoid();
        });
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("BadLookupSwitch", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.SWITCH_KEYS passed");
    }
}
