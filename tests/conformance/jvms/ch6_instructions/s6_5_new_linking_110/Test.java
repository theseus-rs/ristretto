import support.*;
public class Test {
    public static abstract class Abs {}
    public interface Iface {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("NewAbstract")
            .withMethod(9, "abs", "()V", 1, 0, c -> c.newObject("Test$Abs").pop().returnVoid())
            .withMethod(9, "iface", "()V", 1, 0, c -> c.newObject("Test$Iface").pop().returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("NewAbstract", bytes);
        for (String m : new String[]{"abs", "iface"}) {
            try {
                cls.getMethod(m).invoke(null);
                throw new AssertionError(m + " expected InstantiationError");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof InstantiationError)) throw e.getCause();
            }
        }
        System.out.println("JVMS.6.5.NEW.LINKING-110 passed");
    }
}
