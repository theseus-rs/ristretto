import java.lang.reflect.*;
public class Test {
    private int mine = 1;
    public static void main(String[] args) throws Exception {
        Field own = Test.class.getDeclaredField("mine");
        Test t = new Test();
        if (!own.trySetAccessible() || !own.canAccess(t)) throw new AssertionError("own private");
        // AccessibleObject on own class succeeds; verify String.value (private in java.base)
        Field sv = String.class.getDeclaredField("value");
        if (sv.canAccess("abc")) throw new AssertionError("private java.base field accessible without open");
        System.out.println("API.REFLECT.MODULE_ACCESSIBILITY passed");
    }
}
