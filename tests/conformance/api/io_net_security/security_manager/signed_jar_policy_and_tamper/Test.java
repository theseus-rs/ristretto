import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.AccessControlException;
import java.security.AccessController;
import java.security.CodeSigner;
import java.security.CodeSource;
import java.security.Policy;
import java.security.ProtectionDomain;
import java.security.URIParameter;
import java.security.cert.Certificate;
import java.util.ArrayList;
import java.util.List;
import java.util.PropertyPermission;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.jar.JarOutputStream;

public class Test {
    public interface JarWorker {
        String checkSignedProp();
    }

    public static class JarWorkerImpl implements JarWorker {
        @Override
        @SuppressWarnings("removal")
        public String checkSignedProp() {
            try {
                AccessController.checkPermission(new PropertyPermission("signed.only.prop", "read"));
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }
    }

    private static File findJdkTool(String name) {
        String exe = System.getProperty("os.name", "").toLowerCase().contains("win")
                ? name + ".exe" : name;
        File home = new File(System.getProperty("java.home"));
        File direct = new File(new File(home, "bin"), exe);
        if (direct.isFile()) {
            return direct;
        }
        File parent = new File(new File(home.getParentFile(), "bin"), exe);
        if (parent.isFile()) {
            return parent;
        }
        throw new IllegalStateException("JDK tool not found: " + name);
    }

    private static void runTool(List<String> cmd) throws Exception {
        ProcessBuilder pb = new ProcessBuilder(cmd);
        pb.redirectErrorStream(true);
        Process p = pb.start();
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        try (InputStream in = p.getInputStream()) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
        }
        int code = p.waitFor();
        if (code != 0) {
            throw new IOException("Tool failed (" + code + "): " + cmd + "\n"
                    + new String(out.toByteArray(), StandardCharsets.UTF_8));
        }
    }

    private static void writeJar(File jarFile, String entryName, byte[] classBytes) throws IOException {
        try (JarOutputStream jos = new JarOutputStream(new FileOutputStream(jarFile))) {
            jos.putNextEntry(new JarEntry(entryName));
            jos.write(classBytes);
            jos.closeEntry();
        }
    }

    private static void createTamperedCopy(File signedJar, File tamperedJar, String targetEntry) throws IOException {
        try (JarFile jf = new JarFile(signedJar, false);
             JarOutputStream jos = new JarOutputStream(new FileOutputStream(tamperedJar))) {
            java.util.Enumeration<JarEntry> entries = jf.entries();
            while (entries.hasMoreElements()) {
                JarEntry e = entries.nextElement();
                jos.putNextEntry(new JarEntry(e.getName()));
                byte[] data;
                try (InputStream in = jf.getInputStream(e)) {
                    ByteArrayOutputStream bos = new ByteArrayOutputStream();
                    byte[] buf = new byte[4096];
                    int n;
                    while ((n = in.read(buf)) != -1) {
                        bos.write(buf, 0, n);
                    }
                    data = bos.toByteArray();
                }
                if (targetEntry.equals(e.getName()) && data.length > 0) {
                    data[data.length - 1] ^= 0x01;
                }
                jos.write(data);
                jos.closeEntry();
            }
        }
    }

    private static void deleteRecursive(File f) {
        if (f == null || !f.exists()) {
            return;
        }
        File[] children = f.listFiles();
        if (children != null) {
            for (File c : children) {
                deleteRecursive(c);
            }
        }
        f.delete();
    }

    @SuppressWarnings("removal")
    public static void main(String[] args) throws Exception {
        File tmpDir = Files.createTempDirectory("sm-signed-jar-test").toFile();
        Policy originalPolicy = Policy.getPolicy();
        try {
            File keystore = new File(tmpDir, "test.jks");
            File unsignedJar = new File(tmpDir, "unsigned.jar");
            File signedJar = new File(tmpDir, "signed.jar");
            File tamperedJar = new File(tmpDir, "tampered.jar");

            String entryName = JarWorkerImpl.class.getName().replace('.', '/') + ".class";
            byte[] workerBytes = DomainHelper.readClassBytes(JarWorkerImpl.class);
            writeJar(unsignedJar, entryName, workerBytes);
            writeJar(signedJar, entryName, workerBytes);

            List<String> keytoolCmd = new ArrayList<String>();
            keytoolCmd.add(findJdkTool("keytool").getAbsolutePath());
            keytoolCmd.add("-genkeypair");
            keytoolCmd.add("-alias");
            keytoolCmd.add("signer");
            keytoolCmd.add("-keyalg");
            keytoolCmd.add("RSA");
            keytoolCmd.add("-keysize");
            keytoolCmd.add("2048");
            keytoolCmd.add("-dname");
            keytoolCmd.add("CN=TestSigner");
            keytoolCmd.add("-validity");
            keytoolCmd.add("365");
            keytoolCmd.add("-keystore");
            keytoolCmd.add(keystore.getAbsolutePath());
            keytoolCmd.add("-storetype");
            keytoolCmd.add("JKS");
            keytoolCmd.add("-storepass");
            keytoolCmd.add("changeit");
            keytoolCmd.add("-keypass");
            keytoolCmd.add("changeit");
            runTool(keytoolCmd);

            List<String> jarsignerCmd = new ArrayList<String>();
            jarsignerCmd.add(findJdkTool("jarsigner").getAbsolutePath());
            jarsignerCmd.add("-keystore");
            jarsignerCmd.add(keystore.getAbsolutePath());
            jarsignerCmd.add("-storetype");
            jarsignerCmd.add("JKS");
            jarsignerCmd.add("-storepass");
            jarsignerCmd.add("changeit");
            jarsignerCmd.add("-keypass");
            jarsignerCmd.add("changeit");
            jarsignerCmd.add(signedJar.getAbsolutePath());
            jarsignerCmd.add("signer");
            runTool(jarsignerCmd);

            createTamperedCopy(signedJar, tamperedJar, entryName);

            // Policy granting signed.only.prop ONLY to code signedBy "signer"
            File policyFile = new File(tmpDir, "signed.policy");
            String ksUrl = keystore.toURI().toURL().toExternalForm();
            String testCodeBase = Test.class.getProtectionDomain().getCodeSource().getLocation().toExternalForm();
            String policyText =
                    "keystore \"" + ksUrl + "\", \"JKS\";\n"
                    + "grant codeBase \"" + testCodeBase + "\" {\n"
                    + "    permission java.security.AllPermission;\n"
                    + "};\n"
                    + "grant signedBy \"signer\" {\n"
                    + "    permission java.util.PropertyPermission \"signed.only.prop\", \"read\";\n"
                    + "};\n";
            Files.write(policyFile.toPath(), policyText.getBytes(StandardCharsets.UTF_8));

            Policy signedPolicy = Policy.getInstance("JavaPolicy", new URIParameter(policyFile.toURI()));
            Policy.setPolicy(signedPolicy);

            // Load signed JAR via child-first URLClassLoader
            URLClassLoader signedLoader = new URLClassLoader(new URL[]{signedJar.toURI().toURL()}, Test.class.getClassLoader()) {
                @Override
                protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                    if (JarWorkerImpl.class.getName().equals(name)) {
                        Class<?> c = findLoadedClass(name);
                        if (c == null) {
                            c = findClass(name);
                        }
                        if (resolve) {
                            resolveClass(c);
                        }
                        return c;
                    }
                    return super.loadClass(name, resolve);
                }
            };
            try {
                Class<?> signedClass = signedLoader.loadClass(JarWorkerImpl.class.getName());
                ProtectionDomain pd = signedClass.getProtectionDomain();
                CodeSource cs = pd.getCodeSource();
                Certificate[] certs = cs != null ? cs.getCertificates() : null;
                CodeSigner[] signers = cs != null ? cs.getCodeSigners() : null;
                Object[] classSigners = signedClass.getSigners();
                System.out.println("signed.certs=" + (certs != null && certs.length > 0));
                System.out.println("signed.codeSigners=" + (signers != null && signers.length > 0));
                System.out.println("signed.classSigners=" + (classSigners != null && classSigners.length > 0));

                JarWorker worker = (JarWorker) signedClass.getDeclaredConstructor().newInstance();
                System.out.println("signed.check=" + worker.checkSignedProp());
            } finally {
                signedLoader.close();
            }

            // Load unsigned JAR
            URLClassLoader unsignedLoader = new URLClassLoader(new URL[]{unsignedJar.toURI().toURL()}, Test.class.getClassLoader()) {
                @Override
                protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                    if (JarWorkerImpl.class.getName().equals(name)) {
                        Class<?> c = findLoadedClass(name);
                        if (c == null) {
                            c = findClass(name);
                        }
                        if (resolve) {
                            resolveClass(c);
                        }
                        return c;
                    }
                    return super.loadClass(name, resolve);
                }
            };
            try {
                Class<?> unsignedClass = unsignedLoader.loadClass(JarWorkerImpl.class.getName());
                JarWorker worker = (JarWorker) unsignedClass.getDeclaredConstructor().newInstance();
                System.out.println("unsigned.check=" + worker.checkSignedProp());
            } finally {
                unsignedLoader.close();
            }

            // Load tampered signed JAR -> must throw SecurityException
            URLClassLoader tamperedLoader = new URLClassLoader(new URL[]{tamperedJar.toURI().toURL()}, Test.class.getClassLoader()) {
                @Override
                protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                    if (JarWorkerImpl.class.getName().equals(name)) {
                        Class<?> c = findLoadedClass(name);
                        if (c == null) {
                            c = findClass(name);
                        }
                        if (resolve) {
                            resolveClass(c);
                        }
                        return c;
                    }
                    return super.loadClass(name, resolve);
                }
            };
            try {
                tamperedLoader.loadClass(JarWorkerImpl.class.getName());
                System.out.println("tampered=UNEXPECTED_OK");
            } catch (SecurityException e) {
                System.out.println("tampered=SecurityException");
            } finally {
                tamperedLoader.close();
            }
        } finally {
            Policy.setPolicy(originalPolicy);
            deleteRecursive(tmpDir);
        }
    }
}
