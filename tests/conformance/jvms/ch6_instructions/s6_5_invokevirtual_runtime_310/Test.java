import java.lang.invoke.*;
public class Test {
    final int x = 7;
    public static void main(String[] args) throws Throwable {
        VarHandle vh = MethodHandles.lookup().findVarHandle(Test.class, "x", int.class);
        try {
            vh.set(new Test(), 9);
            throw new AssertionError("expected UnsupportedOperationException");
        } catch (UnsupportedOperationException expected) {}
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-310 passed");
    }
}
