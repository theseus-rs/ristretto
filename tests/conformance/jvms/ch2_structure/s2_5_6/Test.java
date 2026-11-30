import java.lang.reflect.*;
public class Test {
    static Method self;
    public static void bounce() throws Exception {
        self.invoke(null);
    }
    public static void main(String[] args) throws Exception {
        self = Test.class.getMethod("bounce");
        try {
            bounce();
            throw new AssertionError("expected StackOverflowError");
        } catch (StackOverflowError expected) {
        } catch (InvocationTargetException e) {
            Throwable root = e;
            while (root.getCause() != null) root = root.getCause();
            if (!(root instanceof StackOverflowError)) throw new AssertionError("wrong root", root);
        }
        System.out.println("JVMS.2.5.6 passed");
    }
}
