import java.io.BufferedReader;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.nio.charset.StandardCharsets;

public class Test {
    public static void main(String[] args) throws Exception {
        // 1. Regular file: available() reports remaining bytes without altering position.
        File tmp = File.createTempFile("fis_special_", ".txt");
        tmp.deleteOnExit();
        byte[] content = "line1\nline2\n".getBytes(StandardCharsets.UTF_8);
        try (FileOutputStream out = new FileOutputStream(tmp)) {
            out.write(content);
        }
        try (FileInputStream in = new FileInputStream(tmp)) {
            int avail0 = in.available();
            int b0 = in.read();
            int avail1 = in.available();
            System.out.println("regular_avail=" + (avail0 == content.length) + "," + (avail1 == content.length - 1) + "," + (b0 == 'l'));
        }
        try (FileInputStream in = new FileInputStream(tmp)) {
            // These bulk methods were introduced after Java 8.
            java.lang.reflect.Method readN = FileInputStream.class.getMethod("readNBytes", int.class);
            java.lang.reflect.Method readAll = FileInputStream.class.getMethod("readAllBytes");
            if (in.read() != content[0]) throw new AssertionError("initial byte");
            byte[] prefix = (byte[]) readN.invoke(in, 3);
            byte[] rest = (byte[]) readAll.invoke(in);
            if (!java.util.Arrays.equals(prefix, java.util.Arrays.copyOfRange(content, 1, 4))
                    || !java.util.Arrays.equals(rest, java.util.Arrays.copyOfRange(content, 4, content.length))
                    || ((byte[]) readN.invoke(in, 7)).length != 0) {
                throw new AssertionError("bulk reads lost the descriptor position");
            }
            File nullDevice = new File("/dev/null");
            if (nullDevice.exists()) {
                try (FileInputStream empty = new FileInputStream(nullDevice)) {
                    if (((byte[]) readAll.invoke(empty)).length != 0) throw new AssertionError("device EOF");
                }
            }
        } catch (NoSuchMethodException unavailableOnJava8) {
            if (!"1.8".equals(System.getProperty("java.specification.version"))) throw unavailableOnJava8;
        }
        try (BufferedReader br = new BufferedReader(new FileReader(tmp))) {
            String l1 = br.readLine();
            String l2 = br.readLine();
            String l3 = br.readLine();
            System.out.println("regular_lines=" + "line1".equals(l1) + "," + "line2".equals(l2) + "," + (l3 == null));
        }

        // 2. Virtual/pseudo files (e.g. /proc/meminfo on Linux where SEEK_END returns EINVAL).
        boolean procOk = true;
        File procMemInfo = new File("/proc/meminfo");
        if (procMemInfo.exists() && procMemInfo.canRead()) {
            try (FileInputStream in = new FileInputStream(procMemInfo)) {
                int avail = in.available();
                if (avail < 0) {
                    procOk = false;
                }
            }
            try (BufferedReader br = new BufferedReader(new FileReader(procMemInfo))) {
                int lines = 0;
                String line;
                while ((line = br.readLine()) != null) {
                    if (!line.isEmpty()) {
                        lines++;
                    }
                }
                if (lines == 0) {
                    procOk = false;
                }
            }
        }
        System.out.println("proc_ok=" + procOk);

        // 3. Character/null device (/dev/null on Unix).
        boolean devNullOk = true;
        File devNull = new File("/dev/null");
        if (devNull.exists() && devNull.canRead()) {
            try (FileInputStream in = new FileInputStream(devNull)) {
                if (in.available() != 0 || in.read() != -1) {
                    devNullOk = false;
                }
            }
        }
        System.out.println("dev_null_ok=" + devNullOk);
    }
}
