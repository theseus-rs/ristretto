import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

public class Test {
    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        Thread current = Thread.currentThread();

        boolean stopUnsupported = false;
        try {
            current.stop();
        } catch (UnsupportedOperationException expected) {
            stopUnsupported = true;
        }
        System.out.println("stop.unsupported=" + stopUnsupported);

        for (String name : new String[]{"suspend", "resume"}) {
            try {
                Method method = Thread.class.getMethod(name);
                try {
                    method.invoke(current);
                    System.out.println(name + ".outcome=completed");
                } catch (InvocationTargetException ex) {
                    System.out.println(name + ".outcome=" + ex.getCause().getClass().getSimpleName());
                }
            } catch (NoSuchMethodException removed) {
                System.out.println(name + ".outcome=removed");
            }
        }
    }
}
