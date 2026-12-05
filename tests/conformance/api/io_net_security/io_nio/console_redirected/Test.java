import java.io.Console;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Console console = System.console();
        Checks.assertTrue(console == null, "System.console() is null when stdin/stdout are redirected");
        System.out.println("API.IONIO.CONSOLE_REDIRECTED passed");
    }
}
