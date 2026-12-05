import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;

public class Test {
    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempFile("ristretto-mmap-load", ".bin");
        try {
            byte[] initial = "0123456789abcdef".getBytes(StandardCharsets.UTF_8);
            Files.write(temp, initial);

            try (FileChannel channel = FileChannel.open(
                    temp, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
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

            byte[] disk = Files.readAllBytes(temp);
            System.out.println("disk=" + new String(disk, StandardCharsets.UTF_8));
        } finally {
            Files.deleteIfExists(temp);
        }
    }
}
