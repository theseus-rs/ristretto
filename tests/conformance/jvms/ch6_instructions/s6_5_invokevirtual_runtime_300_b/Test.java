import java.lang.invoke.*;
public class Test {
    static int id(int x) { return x; }
    public static void main(String[] args) throws Throwable {
        MethodHandle mh = MethodHandles.lookup().findStatic(Test.class, "id", MethodType.methodType(int.class, int.class));
        try {
            int bad = (int) mh.invoke(1, 2);
            throw new AssertionError("expected WMTE: " + bad);
        } catch (WrongMethodTypeException expected) {}
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-300-B passed");
    }
}
