import java.lang.reflect.Array;

public class Test {
    public static void main(String[] args) {
        try {
            Array.newInstance(int.class, new int[0]);
            System.out.println("EMPTY_DIMS:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("EMPTY_DIMS:" + t.getClass().getName());
        }
    }
}
