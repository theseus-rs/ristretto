import java.io.IOException;
import java.lang.reflect.Method;
public class Test {
    public static void declared() throws IOException, ClassNotFoundException {}
    public static void main(String[] args) throws Exception {
        Method m = Test.class.getMethod("declared");
        Class<?>[] ex = m.getExceptionTypes();
        if (ex.length != 2 || ex[0] != IOException.class || ex[1] != ClassNotFoundException.class) {
            throw new AssertionError("Exceptions attribute mismatch");
        }
        System.out.println("JVMS.4.7.5 passed");
    }
}
