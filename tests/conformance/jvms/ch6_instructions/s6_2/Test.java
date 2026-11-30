import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        for (int op : new int[]{0xCA, 0xFE, 0xFF}) {
            String name = "Reserved" + op;
            byte[] bytes = ClassBuilder.of(name).withMethod(9, "run", "()V", 1, 0, c -> c.u1(op).returnVoid()).build();
            try {
                Class<?> cls = new MemoryLoader().define(name, bytes);
                cls.getMethod("run").invoke(null);
                throw new AssertionError("reserved opcode accepted: " + op);
            } catch (ClassFormatError | VerifyError expected) {
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
            }
        }
        System.out.println("JVMS.6.2 passed");
    }
}
