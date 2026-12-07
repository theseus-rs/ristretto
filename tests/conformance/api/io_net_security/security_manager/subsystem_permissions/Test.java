import java.io.File;
import java.io.FileInputStream;
import java.io.FilePermission;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketPermission;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.AccessControlException;
import java.security.Security;
import java.security.SecurityPermission;
import java.util.PropertyPermission;

public class Test {
    public interface SubsystemWorker {
        String readFile(File f);
        String writeFile(File f);
        String readProp(String key);
        String writeProp(String key, String val);
        String readEnv(String key);
        String setOut();
        String bindSocket();
        String connectSocket(int port);
        String exitVm();
        String setSecProp(String key, String val);
    }

    public static class SubsystemWorkerImpl implements SubsystemWorker {
        @Override
        public String readFile(File f) {
            try (FileInputStream in = new FileInputStream(f)) {
                return "ALLOWED:" + in.read();
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String writeFile(File f) {
            try {
                Files.write(f.toPath(), "x".getBytes(StandardCharsets.UTF_8));
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String readProp(String key) {
            try {
                System.getProperty(key);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String writeProp(String key, String val) {
            try {
                System.setProperty(key, val);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String readEnv(String key) {
            try {
                System.getenv(key);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String setOut() {
            try {
                System.setOut(System.out);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String bindSocket() {
            try (ServerSocket ss = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
                return "ALLOWED:" + (ss.getLocalPort() > 0);
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String connectSocket(int port) {
            try (Socket s = new Socket(InetAddress.getLoopbackAddress(), port)) {
                return "ALLOWED:" + s.isConnected();
            } catch (AccessControlException e) {
                return "DENIED";
            } catch (Exception e) {
                return "ERR:" + e.getClass().getSimpleName();
            }
        }

        @Override
        public String exitVm() {
            try {
                System.exit(42);
                return "UNEXPECTED_OK";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }

        @Override
        public String setSecProp(String key, String val) {
            try {
                Security.setProperty(key, val);
                return "ALLOWED";
            } catch (AccessControlException e) {
                return "DENIED";
            }
        }
    }

    public static void main(String[] args) throws Exception {
        File tmpFile = File.createTempFile("sm-subsystem-", ".txt");
        try {
            Files.write(tmpFile.toPath(), "A".getBytes(StandardCharsets.UTF_8));

            Class<?> deniedCls = DomainHelper.loadInStaticDomain(
                    SubsystemWorkerImpl.class, "file:/synthetic/sub-none/");
            SubsystemWorker denied = (SubsystemWorker) deniedCls.getDeclaredConstructor().newInstance();

            Class<?> grantedCls = DomainHelper.loadInStaticDomain(
                    SubsystemWorkerImpl.class,
                    "file:/synthetic/sub-granted/",
                    new FilePermission(tmpFile.getAbsolutePath(), "read,write"),
                    new PropertyPermission("sub.test.prop", "read,write"),
                    new RuntimePermission("getenv.PATH"),
                    new RuntimePermission("setIO"),
                    new SocketPermission("127.0.0.1:*", "listen,connect,resolve"),
                    new SocketPermission("localhost:*", "listen,connect,resolve"),
                    new SecurityPermission("setProperty.sm.custom.secprop"));
            SubsystemWorker granted = (SubsystemWorker) grantedCls.getDeclaredConstructor().newInstance();

            System.out.println("denied.readFile=" + denied.readFile(tmpFile));
            System.out.println("granted.readFile=" + granted.readFile(tmpFile));
            System.out.println("denied.writeFile=" + denied.writeFile(tmpFile));
            System.out.println("granted.writeFile=" + granted.writeFile(tmpFile));

            System.out.println("denied.readProp=" + denied.readProp("sub.test.prop"));
            System.out.println("granted.readProp=" + granted.readProp("sub.test.prop"));
            System.out.println("denied.writeProp=" + denied.writeProp("sub.test.prop", "ok"));
            System.out.println("granted.writeProp=" + granted.writeProp("sub.test.prop", "ok"));

            System.out.println("denied.readEnv=" + denied.readEnv("PATH"));
            System.out.println("granted.readEnv=" + granted.readEnv("PATH"));
            System.out.println("denied.setOut=" + denied.setOut());
            System.out.println("granted.setOut=" + granted.setOut());

            System.out.println("denied.bindSocket=" + denied.bindSocket());
            System.out.println("granted.bindSocket=" + granted.bindSocket());

            try (ServerSocket server = new ServerSocket(0, 1, InetAddress.getLoopbackAddress())) {
                int port = server.getLocalPort();
                Thread accepter = new Thread(new Runnable() {
                    @Override
                    public void run() {
                        try (Socket s = server.accept()) {
                            // accepted once for granted check
                        } catch (Exception ignored) {}
                    }
                });
                accepter.setDaemon(true);
                accepter.start();
                System.out.println("denied.connectSocket=" + denied.connectSocket(port));
                System.out.println("granted.connectSocket=" + granted.connectSocket(port));
                accepter.join(2000);
            }

            System.out.println("denied.exitVm=" + denied.exitVm());
            System.out.println("denied.setSecProp=" + denied.setSecProp("sm.custom.secprop", "v1"));
            System.out.println("granted.setSecProp=" + granted.setSecProp("sm.custom.secprop", "v1"));
        } finally {
            tmpFile.delete();
        }
    }
}
