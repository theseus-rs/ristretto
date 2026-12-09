import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

public class Test {
    public static void main(String[] args) throws Exception {
        Method cloneMethod = Object.class.getDeclaredMethod("clone");
        cloneMethod.setAccessible(true);
        try {
            cloneMethod.invoke(String.class);
            System.out.println("CLASS_CLONE:UNEXPECTED_OK");
        } catch (InvocationTargetException e) {
            System.out.println("CLASS_CLONE:" + e.getCause().getClass().getName());
        }
    }
}
