import java.nio.ByteBuffer;
import java.nio.MappedByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;

public class Test {
    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempFile("ristretto-mmap-shared", ".bin");
        byte[] initial = new byte[8192];
        for (int i = 0; i < initial.length; i++) {
            initial[i] = (byte) ('A' + (i % 26));
        }
        Files.write(temp, initial);

        try (FileChannel ch = FileChannel.open(
                temp, StandardOpenOption.READ, StandardOpenOption.WRITE, StandardOpenOption.DELETE_ON_CLOSE)) {
            MappedByteBuffer rw1 = ch.map(FileChannel.MapMode.READ_WRITE, 0, initial.length);
            MappedByteBuffer rw2 = ch.map(FileChannel.MapMode.READ_WRITE, 0, initial.length);
            MappedByteBuffer ro = ch.map(FileChannel.MapMode.READ_ONLY, 0, initial.length);
            MappedByteBuffer priv = ch.map(FileChannel.MapMode.PRIVATE, 0, initial.length);

            // 1. Write via rw1 WITHOUT calling force(); verify rw2, ro, and FileChannel.read observe it live.
            byte[] patch1 = "LIVE_SHARED_MMAP".getBytes(StandardCharsets.UTF_8);
            rw1.position(16);
            rw1.put(patch1);

            byte[] seenRw2 = new byte[patch1.length];
            rw2.position(16);
            rw2.get(seenRw2);

            byte[] seenRo = new byte[patch1.length];
            ro.position(16);
            ro.get(seenRo);

            ByteBuffer chanBuf = ByteBuffer.allocate(patch1.length);
            int read = ch.read(chanBuf, 16);
            System.out.println("LIVE_RW2:" + new String(seenRw2, StandardCharsets.UTF_8));
            System.out.println("LIVE_RO:" + new String(seenRo, StandardCharsets.UTF_8));
            System.out.println("LIVE_CHANNEL:" + read + ":" + new String(chanBuf.array(), StandardCharsets.UTF_8));

            // 2. Write via FileChannel.write at page 2 (offset 4096); verify rw1 and rw2 observe it live.
            byte[] patch2 = "CHANNEL_TO_MMAP!".getBytes(StandardCharsets.UTF_8);
            ch.write(ByteBuffer.wrap(patch2), 4096);
            byte[] seenFromChannel = new byte[patch2.length];
            rw2.position(4096);
            rw2.get(seenFromChannel);
            System.out.println("CHANNEL_TO_RW2:" + new String(seenFromChannel, StandardCharsets.UTF_8));

            // 3. PRIVATE (copy-on-write) mapping isolates writes from sibling mappings and file.
            byte[] cowPatch = "PRIVATE_COW_ONLY".getBytes(StandardCharsets.UTF_8);
            priv.position(16);
            priv.put(cowPatch);
            priv.force();

            byte[] seenPriv = new byte[cowPatch.length];
            priv.position(16);
            priv.get(seenPriv);

            byte[] afterCowRw1 = new byte[patch1.length];
            rw1.position(16);
            rw1.get(afterCowRw1);

            ByteBuffer afterCowChan = ByteBuffer.allocate(patch1.length);
            ch.read(afterCowChan, 16);

            System.out.println("PRIV_SELF:" + new String(seenPriv, StandardCharsets.UTF_8));
            System.out.println("PRIV_ISOLATED_RW1:" + new String(afterCowRw1, StandardCharsets.UTF_8));
            System.out.println("PRIV_ISOLATED_CHAN:" + new String(afterCowChan.array(), StandardCharsets.UTF_8));

            // 4. load(), isLoaded(), and force() work cleanly.
            rw1.load();
            boolean loaded = rw1.isLoaded();
            rw1.force();
            System.out.println("LOADED:" + loaded);
        }
    }
}
