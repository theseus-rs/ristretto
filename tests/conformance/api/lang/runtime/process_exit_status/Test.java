import java.io.File;
import java.util.concurrent.TimeUnit;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        int[] codes = {0, 7, 42, 125};
        Process[] children = new Process[codes.length];
        try {
            for (int i = 0; i < codes.length; i++) {
                ProcessBuilder builder = File.separatorChar == '\\'
                        ? new ProcessBuilder("cmd", "/d", "/c", "exit /b " + codes[i])
                        : new ProcessBuilder("/bin/sh", "-c", "exit " + codes[i]);
                children[i] = builder.start();
            }
            for (int i = children.length - 1; i >= 0; i--) {
                Process child = children[i];
                Checks.assertTrue(child.waitFor(5, TimeUnit.SECONDS), "child terminated");
                Checks.assertFalse(child.isAlive(), "child has exited");
                Checks.assertEquals(codes[i], child.exitValue(), "exit status belongs to this child");
                Checks.assertEquals(codes[i], child.waitFor(), "subsequent wait preserves status");
            }
        } finally {
            for (Process child : children) {
                if (child != null && child.isAlive()) {
                    child.destroyForcibly().waitFor();
                }
            }
        }
        System.out.println("child exit statuses passed");
    }
}
