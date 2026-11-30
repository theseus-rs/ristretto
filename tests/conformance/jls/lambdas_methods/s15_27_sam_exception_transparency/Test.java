import java.io.IOException;
public class Test {
    interface Throwing<T> { T call() throws IOException; }
    public static void main(String[] args) {
        Throwing<String> io = () -> { throw new IOException("io-err"); };
        try { io.call(); throw new AssertionError("expected IOException"); } catch (IOException e) {
            if (!"io-err".equals(e.getMessage())) throw new AssertionError();
        }
        System.out.println("JLS.15.27.SAM_EXCEPTION_TRANSPARENCY passed");
    }
}
