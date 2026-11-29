import java.lang.invoke.*;
public class Test {
    int x = 5;
    public static void main(String[] args) throws Throwable {
        VarHandle vh = MethodHandles.lookup().findVarHandle(Test.class, "x", int.class).withInvokeExactBehavior();
        Test t = new Test();
        vh.set(t, 9);
        if ((int) vh.get(t) != 9) throw new AssertionError("exact get");
        try {
            vh.set((Object) t, 10);
            throw new AssertionError("inexact accepted");
        } catch (WrongMethodTypeException expected) {}
        System.out.println("JVMS.2.9.3 passed");
    }
}
