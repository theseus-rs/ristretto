import java.io.DataInputStream;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;

public class Test {
    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempFile("ristretto-mmap-load", ".bin");
        byte[] initial = "0123456789abcdef".getBytes(StandardCharsets.UTF_8);
        Files.write(temp, initial);
        // Keep an independent reader open. A mapping can outlive its channel on Windows,
        // so let the OS remove the file when the last handle or mapping is released.
        try (DataInputStream reader = new DataInputStream(Files.newInputStream(temp))) {
            try (FileChannel channel = FileChannel.open(
                    temp, StandardOpenOption.READ, StandardOpenOption.WRITE, StandardOpenOption.DELETE_ON_CLOSE)) {
                MappedByteBuffer buf = channel.map(FileChannel.MapMode.READ_WRITE, 0, initial.length);
                boolean loadSame = (buf.load() == buf);
                System.out.println("load.same=" + loadSame);

                byte[] before = new byte[initial.length];
                buf.get(before);
                System.out.println("before=" + new String(before, StandardCharsets.UTF_8));

                buf.position(0);
                buf.put("HELLO_MAPPED_IO!".getBytes(StandardCharsets.UTF_8));
                boolean forceSame = (buf.force() == buf);
                System.out.println("force.same=" + forceSame);

                // Calling load() again after writes must preserve modified bytes.
                buf.load();
                buf.position(0);
                byte[] afterLoad = new byte[initial.length];
                buf.get(afterLoad);
                System.out.println("afterLoad=" + new String(afterLoad, StandardCharsets.UTF_8));
            }

            byte[] disk = new byte[initial.length];
            reader.readFully(disk);
            if (reader.read() != -1) throw new AssertionError("unexpected trailing bytes");
            System.out.println("disk=" + new String(disk, StandardCharsets.UTF_8));
        }
    }
}
