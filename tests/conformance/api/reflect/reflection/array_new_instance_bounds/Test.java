import java.lang.reflect.Array;

public class Test {
    public static void main(String[] args) {
        // Negative dimension must throw NegativeArraySizeException.
        try {
            Array.newInstance(String.class, -1);
            System.out.println("NEG_1D:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("NEG_1D:" + t.getClass().getName());
        }

        try {
            Array.newInstance(String.class, 2, -3);
            System.out.println("NEG_ND:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("NEG_ND:" + t.getClass().getName());
        }

        // void.class component must throw IllegalArgumentException.
        try {
            Array.newInstance(void.class, 1);
            System.out.println("VOID_COMP:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("VOID_COMP:" + t.getClass().getName());
        }

        // > 255 dimensions must throw IllegalArgumentException.
        try {
            Array.newInstance(int.class, new int[256]);
            System.out.println("MAX_DIMS:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("MAX_DIMS:" + t.getClass().getName());
        }

        // Null component type must throw NullPointerException.
        try {
            Array.newInstance(null, 1);
            System.out.println("NULL_COMP:UNEXPECTED_OK");
        } catch (Throwable t) {
            System.out.println("NULL_COMP:" + t.getClass().getName());
        }
    }
}
