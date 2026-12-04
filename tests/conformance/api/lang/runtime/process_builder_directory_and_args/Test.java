import java.io.BufferedReader;
import java.io.File;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

public class Test {
    private static String runProcess(ProcessBuilder pb) throws Exception {
        Process p = pb.start();
        StringBuilder out = new StringBuilder();
        try (BufferedReader br = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
            String line;
            while ((line = br.readLine()) != null) {
                out.append(line).append('\n');
            }
        }
        int code = p.waitFor();
        if (code != 0) {
            throw new AssertionError("Process exited with " + code + ": " + out);
        }
        return out.toString();
    }

    public static void main(String[] args) throws Exception {
        boolean isWindows = File.separatorChar == '\\';
        Path tmpDir = Files.createTempDirectory("pb_dir_test_");
        Path marker = tmpDir.resolve("marker_present.txt");
        Files.write(marker, "ok".getBytes(StandardCharsets.UTF_8));
        try {
            // 1. Working directory + custom environment variable
            if (isWindows) {
                ProcessBuilder pb = new ProcessBuilder(
                        "cmd", "/c",
                        "if exist marker_present.txt (if \"%PB_TEST_ENV%\"==\"custom_value_42\" (exit /b 0) else (exit /b 2)) else (exit /b 1)");
                pb.directory(tmpDir.toFile());
                pb.environment().put("PB_TEST_ENV", "custom_value_42");
                int code = pb.start().waitFor();
                System.out.println("has_marker=" + (code == 0));
                System.out.println("env_ok=" + (code == 0));
            } else {
                ProcessBuilder pb = new ProcessBuilder(
                        "/bin/sh", "-c",
                        "test -f marker_present.txt && echo HAS_MARKER; echo ENV=$PB_TEST_ENV");
                pb.directory(tmpDir.toFile());
                pb.environment().put("PB_TEST_ENV", "custom_value_42");
                String out = runProcess(pb);
                System.out.println("has_marker=" + out.contains("HAS_MARKER"));
                System.out.println("env_ok=" + out.contains("ENV=custom_value_42"));
            }

            // 2. Empty argument preservation on Unix (and trivial pass on Windows)
            boolean emptyArgOk = true;
            if (!isWindows) {
                ProcessBuilder pbEmpty = new ProcessBuilder("/bin/sh", "-c", "echo argc=$# a1=[$1] a2=[$2]", "_", "", "second");
                pbEmpty.directory(tmpDir.toFile());
                String emptyOut = runProcess(pbEmpty).trim();
                emptyArgOk = "argc=2 a1=[] a2=[second]".equals(emptyOut);
            }
            System.out.println("empty_arg_ok=" + emptyArgOk);

            // 3. Missing executable throws IOException (not InternalError)
            boolean missingIoe = false;
            try {
                new ProcessBuilder("/nonexistent_ristretto_cmd_987654321").start();
            } catch (IOException e) {
                missingIoe = true;
            }
            System.out.println("missing_ioe=" + missingIoe);

            // 4. Child stdout buffered in pipe is drained and readable even after process exit.
            boolean postExitDrainOk = true;
            if (!isWindows) {
                ProcessBuilder pbDrain = new ProcessBuilder("/bin/sh", "-c", "echo DRAINED_AFTER_EXIT");
                Process pDrain = pbDrain.start();
                int drainCode = pDrain.waitFor();
                Thread.sleep(50);
                StringBuilder drainOut = new StringBuilder();
                try (BufferedReader br = new BufferedReader(
                        new InputStreamReader(pDrain.getInputStream(), StandardCharsets.UTF_8))) {
                    String line;
                    while ((line = br.readLine()) != null) {
                        drainOut.append(line);
                    }
                }
                postExitDrainOk = (drainCode == 0) && "DRAINED_AFTER_EXIT".equals(drainOut.toString());
            }
            System.out.println("post_exit_drain_ok=" + postExitDrainOk);

            // 5. Reading from a child pipe before the child writes blocks cleanly (no EAGAIN).
            boolean delayedPipeOk = true;
            if (!isWindows) {
                ProcessBuilder pbDelay = new ProcessBuilder("/bin/sh", "-c", "sleep 0.1; echo DELAYED_PIPE_OK");
                String delayOut = runProcess(pbDelay).trim();
                delayedPipeOk = "DELAYED_PIPE_OK".equals(delayOut);
            }
            System.out.println("delayed_pipe_ok=" + delayedPipeOk);
        } finally {
            Files.deleteIfExists(marker);
            Files.deleteIfExists(tmpDir);
        }
    }
}
