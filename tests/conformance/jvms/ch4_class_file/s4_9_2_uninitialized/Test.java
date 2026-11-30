import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Return uninitialized object from `new` without calling <init>
        byte[] bytes = ClassBuilder.of("ReturnUninit")
            .withMethod(9, "bad", "()Ljava/lang/Object;", 1, 0, c -> c.newObject("java/lang/Object").areturn()).build();
        try {
            Class<?> cls = new MemoryLoader().define("ReturnUninit", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.2.UNINITIALIZED passed");
    }
}
