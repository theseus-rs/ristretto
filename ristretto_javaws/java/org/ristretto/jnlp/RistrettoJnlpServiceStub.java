package org.ristretto.jnlp;

import java.awt.Desktop;
import java.awt.Toolkit;
import java.awt.datatransfer.Clipboard;
import java.awt.datatransfer.Transferable;
import java.awt.print.PageFormat;
import java.awt.print.Pageable;
import java.awt.print.Printable;
import java.awt.print.PrinterException;
import java.awt.print.PrinterJob;
import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.EOFException;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.RandomAccessFile;
import java.net.MalformedURLException;
import java.net.URI;
import java.net.URL;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import javax.jnlp.BasicService;
import javax.jnlp.ClipboardService;
import javax.jnlp.DownloadService;
import javax.jnlp.DownloadService2;
import javax.jnlp.DownloadServiceListener;
import javax.jnlp.ExtendedService;
import javax.jnlp.FileContents;
import javax.jnlp.FileOpenService;
import javax.jnlp.FileSaveService;
import javax.jnlp.IntegrationService;
import javax.jnlp.JNLPRandomAccessFile;
import javax.jnlp.PersistenceService;
import javax.jnlp.PrintService;
import javax.jnlp.ServiceManagerStub;
import javax.jnlp.SingleInstanceListener;
import javax.jnlp.SingleInstanceService;
import javax.jnlp.UnavailableServiceException;

/**
 * Clean-room implementation of all 10 standard JSR-56 {@code javax.jnlp.*} services for Ristretto.
 */
public final class RistrettoJnlpServiceStub implements ServiceManagerStub {
    private final Map<String, Object> services = new HashMap<String, Object>();
    private final SingleInstanceServiceImpl singleInstance;

    public RistrettoJnlpServiceStub(URL codeBase, boolean offline, String[] cachedParts) {
        services.put("javax.jnlp.BasicService", new BasicServiceImpl(codeBase, offline));
        services.put("javax.jnlp.ClipboardService", new ClipboardServiceImpl());
        services.put("javax.jnlp.FileOpenService", new FileOpenServiceImpl());
        services.put("javax.jnlp.FileSaveService", new FileSaveServiceImpl());
        services.put("javax.jnlp.ExtendedService", new ExtendedServiceImpl());
        services.put("javax.jnlp.PersistenceService", new PersistenceServiceImpl());
        services.put("javax.jnlp.PrintService", new PrintServiceImpl());
        services.put("javax.jnlp.DownloadService", new DownloadServiceImpl(cachedParts));
        services.put("javax.jnlp.DownloadService2", new DownloadService2Impl(cachedParts));
        this.singleInstance = new SingleInstanceServiceImpl();
        services.put("javax.jnlp.SingleInstanceService", singleInstance);
        services.put("javax.jnlp.IntegrationService", new IntegrationServiceImpl());
    }

    public void notifySingleInstanceActivation(String[] args) {
        singleInstance.fireActivation(args);
    }

    @Override
    public Object lookup(String name) throws UnavailableServiceException {
        Object svc = services.get(name);
        if (svc == null) {
            throw new UnavailableServiceException("Service not available: " + name);
        }
        return svc;
    }

    @Override
    public String[] getServiceNames() {
        return services.keySet().toArray(new String[0]);
    }

    private static final class BasicServiceImpl implements BasicService {
        private final URL codeBase;
        private final boolean offline;

        BasicServiceImpl(URL codeBase, boolean offline) {
            this.codeBase = codeBase;
            this.offline = offline;
        }

        @Override
        public URL getCodeBase() {
            return codeBase;
        }

        @Override
        public boolean isOffline() {
            return offline;
        }

        @Override
        public boolean showDocument(URL url) {
            if (url == null) {
                return false;
            }
            if (RistrettoJnlpBridge.showDocument(url.toExternalForm())) {
                return true;
            }
            try {
                if (Desktop.isDesktopSupported()
                        && Desktop.getDesktop().isSupported(Desktop.Action.BROWSE)) {
                    Desktop.getDesktop().browse(URI.create(url.toExternalForm()));
                    return true;
                }
            } catch (Exception ignored) {
                return false;
            }
            return false;
        }

        @Override
        public boolean isWebBrowserSupported() {
            return true;
        }
    }

    private static final class ClipboardServiceImpl implements ClipboardService {
        @Override
        public Transferable getContents() {
            Clipboard cb = Toolkit.getDefaultToolkit().getSystemClipboard();
            return cb.getContents(null);
        }

        @Override
        public void setContents(Transferable contents) {
            Clipboard cb = Toolkit.getDefaultToolkit().getSystemClipboard();
            cb.setContents(contents, null);
        }
    }

    private static final class FileOpenServiceImpl implements FileOpenService {
        @Override
        public FileContents openFileDialog(String pathHint, String[] extensions)
                throws IOException {
            String[] selected = RistrettoJnlpBridge.showOpenFileDialog(pathHint, extensions, false);
            if (selected == null || selected.length == 0 || selected[0] == null) {
                return null;
            }
            return new DiskFileContents(new File(selected[0]));
        }

        @Override
        public FileContents[] openMultiFileDialog(String pathHint, String[] extensions)
                throws IOException {
            String[] selected = RistrettoJnlpBridge.showOpenFileDialog(pathHint, extensions, true);
            if (selected == null || selected.length == 0) {
                return null;
            }
            List<FileContents> list = new ArrayList<FileContents>(selected.length);
            for (String p : selected) {
                if (p != null) {
                    list.add(new DiskFileContents(new File(p)));
                }
            }
            return list.toArray(new FileContents[0]);
        }
    }

    private static final class FileSaveServiceImpl implements FileSaveService {
        @Override
        public FileContents saveFileDialog(
                String pathHint, String[] extensions, InputStream stream, String name)
                throws IOException {
            String path = RistrettoJnlpBridge.showSaveFileDialog(pathHint, extensions, name);
            if (path == null || path.isEmpty()) {
                return null;
            }
            File file = new File(path);
            if (stream != null) {
                try (FileOutputStream fos = new FileOutputStream(file)) {
                    byte[] buf = new byte[8192];
                    int n;
                    while ((n = stream.read(buf)) >= 0) {
                        fos.write(buf, 0, n);
                    }
                }
            }
            return new DiskFileContents(file);
        }

        @Override
        public FileContents saveAsFileDialog(
                String pathHint, String[] extensions, FileContents contents) throws IOException {
            String name = contents != null ? contents.getName() : null;
            InputStream in = contents != null ? contents.getInputStream() : null;
            try {
                return saveFileDialog(pathHint, extensions, in, name);
            } finally {
                if (in != null) {
                    in.close();
                }
            }
        }
    }

    private static final class ExtendedServiceImpl implements ExtendedService {
        @Override
        public FileContents openFile(File file) throws IOException {
            if (file == null) {
                return null;
            }
            return new DiskFileContents(file);
        }

        @Override
        public FileContents[] openFiles(File[] files) throws IOException {
            if (files == null) {
                return new FileContents[0];
            }
            FileContents[] out = new FileContents[files.length];
            for (int i = 0; i < files.length; i++) {
                out[i] = openFile(files[i]);
            }
            return out;
        }
    }

    private static final class PersistenceServiceImpl implements PersistenceService {
        @Override
        public long create(URL url, long maxsize) throws MalformedURLException, IOException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            long granted = RistrettoJnlpBridge.persistenceCreate(url.toExternalForm(), maxsize);
            if (granted < 0L) {
                throw new IOException("Unable to create persistence entry for " + url);
            }
            return granted;
        }

        @Override
        public FileContents get(URL url)
                throws MalformedURLException, IOException, FileNotFoundException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            byte[] data = RistrettoJnlpBridge.persistenceRead(url.toExternalForm());
            if (data == null) {
                throw new FileNotFoundException("No persistence muffin for " + url);
            }
            return new MuffinFileContents(url.toExternalForm(), data);
        }

        @Override
        public void delete(URL url) throws MalformedURLException, IOException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            RistrettoJnlpBridge.persistenceDelete(url.toExternalForm());
        }

        @Override
        public String[] getNames(URL url) throws MalformedURLException, IOException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            String[] names = RistrettoJnlpBridge.persistenceList(url.toExternalForm());
            return names != null ? names : new String[0];
        }

        @Override
        public int getTag(URL url) throws MalformedURLException, IOException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            return RistrettoJnlpBridge.persistenceGetTag(url.toExternalForm());
        }

        @Override
        public void setTag(URL url, int tag) throws MalformedURLException, IOException {
            if (url == null) {
                throw new MalformedURLException("null URL");
            }
            RistrettoJnlpBridge.persistenceSetTag(url.toExternalForm(), tag);
        }
    }

    private static final class PrintServiceImpl implements PrintService {
        @Override
        public PageFormat getDefaultPage() {
            return PrinterJob.getPrinterJob().defaultPage();
        }

        @Override
        public PageFormat showPageFormatDialog(PageFormat page) {
            return PrinterJob.getPrinterJob().pageDialog(page != null ? page : getDefaultPage());
        }

        @Override
        public boolean print(Pageable document) {
            PrinterJob job = PrinterJob.getPrinterJob();
            job.setPageable(document);
            try {
                job.print();
                return true;
            } catch (PrinterException ex) {
                return false;
            }
        }

        @Override
        public boolean print(Printable painter) {
            PrinterJob job = PrinterJob.getPrinterJob();
            job.setPrintable(painter);
            try {
                job.print();
                return true;
            } catch (PrinterException ex) {
                return false;
            }
        }
    }

    private static final class DownloadServiceImpl implements DownloadService {
        private final Set<String> cached = Collections.synchronizedSet(new HashSet<String>());

        DownloadServiceImpl(String[] initialParts) {
            if (initialParts != null) {
                for (String p : initialParts) {
                    if (p != null && !p.isEmpty()) {
                        cached.add(p);
                    }
                }
            }
        }

        @Override
        public boolean isResourceCached(URL ref, String version) {
            return ref != null && cached.contains(ref.toExternalForm());
        }

        @Override
        public boolean isPartCached(String part) {
            return part != null && cached.contains(part);
        }

        @Override
        public boolean isPartCached(String[] parts) {
            if (parts == null) {
                return true;
            }
            for (String p : parts) {
                if (!isPartCached(p)) {
                    return false;
                }
            }
            return true;
        }

        @Override
        public boolean isExtensionPartCached(URL ref, String version, String part) {
            return isPartCached(part);
        }

        @Override
        public boolean isExtensionPartCached(URL ref, String version, String[] parts) {
            return isPartCached(parts);
        }

        @Override
        public void loadResource(URL ref, String version, DownloadServiceListener progress)
                throws IOException {
            if (ref != null) {
                cached.add(ref.toExternalForm());
                if (progress != null) {
                    progress.progress(ref, version, 100, 100, 100);
                }
            }
        }

        @Override
        public void loadPart(String part, DownloadServiceListener progress) throws IOException {
            if (part != null) {
                cached.add(part);
                if (progress != null) {
                    progress.progress(null, null, 100, 100, 100);
                }
            }
        }

        @Override
        public void loadPart(String[] parts, DownloadServiceListener progress) throws IOException {
            if (parts != null) {
                for (String p : parts) {
                    loadPart(p, progress);
                }
            }
        }

        @Override
        public void loadExtensionPart(
                URL ref, String version, String part, DownloadServiceListener progress)
                throws IOException {
            loadPart(part, progress);
        }

        @Override
        public void loadExtensionPart(
                URL ref, String version, String[] parts, DownloadServiceListener progress)
                throws IOException {
            loadPart(parts, progress);
        }

        @Override
        public void removeResource(URL ref, String version) throws IOException {
            if (ref != null) {
                cached.remove(ref.toExternalForm());
            }
        }

        @Override
        public void removePart(String part) throws IOException {
            if (part != null) {
                cached.remove(part);
            }
        }

        @Override
        public void removePart(String[] parts) throws IOException {
            if (parts != null) {
                for (String p : parts) {
                    removePart(p);
                }
            }
        }

        @Override
        public void removeExtensionPart(URL ref, String version, String part) throws IOException {
            removePart(part);
        }

        @Override
        public void removeExtensionPart(URL ref, String version, String[] parts)
                throws IOException {
            removePart(parts);
        }

        @Override
        public DownloadServiceListener getDefaultProgressWindow() {
            return new DownloadServiceListener() {
                @Override
                public void progress(
                        URL url, String version, long readSoFar, long total, int overallPercent) {}

                @Override
                public void validating(
                        URL url, String version, long entry, long total, int overallPercent) {}

                @Override
                public void upgradingArchive(
                        URL url, String version, int patchPercent, int overallPercent) {}

                @Override
                public void downloadFailed(URL url, String version) {}
            };
        }
    }

    private static final class DownloadService2Impl implements DownloadService2 {
        private final List<String> initialResources;

        DownloadService2Impl(String[] initialParts) {
            this.initialResources = initialParts != null
                    ? Arrays.asList(initialParts)
                    : Collections.<String>emptyList();
        }

        @Override
        public ResourceSpec[] getCachedResources(ResourceSpec spec) {
            List<ResourceSpec> out = new ArrayList<ResourceSpec>();
            for (String item : initialResources) {
                if (spec == null || spec.getUrl() == null || item.matches(spec.getUrl())) {
                    out.add(new ResourceSpec(item, spec != null ? spec.getVersion() : null, JAR));
                }
            }
            return out.toArray(new ResourceSpec[0]);
        }

        @Override
        public ResourceSpec[] getUpdateAvailableResources(ResourceSpec spec) throws IOException {
            return new ResourceSpec[0];
        }
    }

    private static final class SingleInstanceServiceImpl implements SingleInstanceService {
        private final List<SingleInstanceListener> listeners =
                new ArrayList<SingleInstanceListener>();

        @Override
        public synchronized void addSingleInstanceListener(SingleInstanceListener sil) {
            if (sil != null && !listeners.contains(sil)) {
                listeners.add(sil);
            }
        }

        @Override
        public synchronized void removeSingleInstanceListener(SingleInstanceListener sil) {
            listeners.remove(sil);
        }

        void fireActivation(String[] args) {
            List<SingleInstanceListener> copy;
            synchronized (this) {
                copy = new ArrayList<SingleInstanceListener>(listeners);
            }
            for (SingleInstanceListener l : copy) {
                l.newActivation(args != null ? args : new String[0]);
            }
        }
    }

    private static final class IntegrationServiceImpl implements IntegrationService {
        private boolean desktopShortcut;
        private boolean menuShortcut;
        private final Set<String> associations = new HashSet<String>();

        @Override
        public boolean requestShortcut(boolean onDesktop, boolean inMenu, String subMenu) {
            if (onDesktop) {
                desktopShortcut = true;
            }
            if (inMenu) {
                menuShortcut = true;
            }
            return true;
        }

        @Override
        public boolean hasDesktopShortcut() {
            return desktopShortcut;
        }

        @Override
        public boolean hasMenuShortcut() {
            return menuShortcut;
        }

        @Override
        public boolean removeShortcuts() {
            desktopShortcut = false;
            menuShortcut = false;
            return true;
        }

        @Override
        public boolean requestAssociation(String mimeType, String[] extensions) {
            if (mimeType != null) {
                associations.add(mimeType);
                return true;
            }
            return false;
        }

        @Override
        public boolean hasAssociation(String mimeType, String[] extensions) {
            return mimeType != null && associations.contains(mimeType);
        }

        @Override
        public boolean removeAssociation(String mimeType, String[] extensions) {
            return mimeType != null && associations.remove(mimeType);
        }
    }

    private static final class DiskFileContents implements FileContents {
        private final File file;
        private long maxLength = 64L * 1024L * 1024L;

        DiskFileContents(File file) {
            this.file = file;
        }

        @Override
        public String getName() {
            return file.getName();
        }

        @Override
        public InputStream getInputStream() throws IOException {
            return new FileInputStream(file);
        }

        @Override
        public OutputStream getOutputStream(boolean overwrite) throws IOException {
            return new FileOutputStream(file, !overwrite);
        }

        @Override
        public long getLength() {
            return file.length();
        }

        @Override
        public boolean canRead() {
            return file.canRead();
        }

        @Override
        public boolean canWrite() {
            return file.canWrite() || !file.exists();
        }

        @Override
        public JNLPRandomAccessFile getRandomAccessFile(String mode) throws IOException {
            return new DiskJnlpRaf(new RandomAccessFile(file, mode));
        }

        @Override
        public long getMaxLength() {
            return maxLength;
        }

        @Override
        public long setMaxLength(long maxlength) {
            this.maxLength = Math.max(0L, maxlength);
            return this.maxLength;
        }
    }

    private static final class MuffinFileContents implements FileContents {
        private final String url;
        private byte[] data;
        private long maxLength = 1024L * 1024L;

        MuffinFileContents(String url, byte[] data) {
            this.url = url;
            this.data = data != null ? data.clone() : new byte[0];
        }

        @Override
        public String getName() {
            int slash = url.lastIndexOf('/');
            return slash >= 0 ? url.substring(slash + 1) : url;
        }

        @Override
        public InputStream getInputStream() {
            return new ByteArrayInputStream(data);
        }

        @Override
        public OutputStream getOutputStream(final boolean overwrite) {
            final ByteArrayOutputStream baos = new ByteArrayOutputStream();
            if (!overwrite && data.length > 0) {
                baos.write(data, 0, data.length);
            }
            return new OutputStream() {
                @Override
                public void write(int b) {
                    baos.write(b);
                }

                @Override
                public void write(byte[] b, int off, int len) {
                    baos.write(b, off, len);
                }

                @Override
                public void flush() throws IOException {
                    data = baos.toByteArray();
                    RistrettoJnlpBridge.persistenceWrite(url, data);
                }

                @Override
                public void close() throws IOException {
                    flush();
                }
            };
        }

        @Override
        public long getLength() {
            return data.length;
        }

        @Override
        public boolean canRead() {
            return true;
        }

        @Override
        public boolean canWrite() {
            return true;
        }

        @Override
        public JNLPRandomAccessFile getRandomAccessFile(String mode) throws IOException {
            return new MemoryJnlpRaf(this);
        }

        @Override
        public long getMaxLength() {
            return maxLength;
        }

        @Override
        public long setMaxLength(long maxlength) {
            this.maxLength = Math.max(0L, maxlength);
            return this.maxLength;
        }

        void replaceData(byte[] updated) {
            this.data = updated;
            RistrettoJnlpBridge.persistenceWrite(url, updated);
        }
    }

    private static final class DiskJnlpRaf implements JNLPRandomAccessFile {
        private final RandomAccessFile raf;

        DiskJnlpRaf(RandomAccessFile raf) {
            this.raf = raf;
        }

        @Override public void close() throws IOException { raf.close(); }
        @Override public long length() throws IOException { return raf.length(); }
        @Override public long getFilePointer() throws IOException { return raf.getFilePointer(); }
        @Override public int read() throws IOException { return raf.read(); }
        @Override public int read(byte[] b, int off, int len) throws IOException { return raf.read(b, off, len); }
        @Override public int read(byte[] b) throws IOException { return raf.read(b); }
        @Override public void seek(long pos) throws IOException { raf.seek(pos); }
        @Override public void setLength(long newLength) throws IOException { raf.setLength(newLength); }
        @Override public void readFully(byte[] b) throws IOException { raf.readFully(b); }
        @Override public void readFully(byte[] b, int off, int len) throws IOException { raf.readFully(b, off, len); }
        @Override public int skipBytes(int n) throws IOException { return raf.skipBytes(n); }
        @Override public boolean readBoolean() throws IOException { return raf.readBoolean(); }
        @Override public byte readByte() throws IOException { return raf.readByte(); }
        @Override public int readUnsignedByte() throws IOException { return raf.readUnsignedByte(); }
        @Override public short readShort() throws IOException { return raf.readShort(); }
        @Override public int readUnsignedShort() throws IOException { return raf.readUnsignedShort(); }
        @Override public char readChar() throws IOException { return raf.readChar(); }
        @Override public int readInt() throws IOException { return raf.readInt(); }
        @Override public long readLong() throws IOException { return raf.readLong(); }
        @Override public float readFloat() throws IOException { return raf.readFloat(); }
        @Override public double readDouble() throws IOException { return raf.readDouble(); }
        @Override public String readLine() throws IOException { return raf.readLine(); }
        @Override public String readUTF() throws IOException { return raf.readUTF(); }
        @Override public void write(int b) throws IOException { raf.write(b); }
        @Override public void write(byte[] b) throws IOException { raf.write(b); }
        @Override public void write(byte[] b, int off, int len) throws IOException { raf.write(b, off, len); }
        @Override public void writeBoolean(boolean v) throws IOException { raf.writeBoolean(v); }
        @Override public void writeByte(int v) throws IOException { raf.writeByte(v); }
        @Override public void writeShort(int v) throws IOException { raf.writeShort(v); }
        @Override public void writeChar(int v) throws IOException { raf.writeChar(v); }
        @Override public void writeInt(int v) throws IOException { raf.writeInt(v); }
        @Override public void writeLong(long v) throws IOException { raf.writeLong(v); }
        @Override public void writeFloat(float v) throws IOException { raf.writeFloat(v); }
        @Override public void writeDouble(double v) throws IOException { raf.writeDouble(v); }
        @Override public void writeBytes(String s) throws IOException { raf.writeBytes(s); }
        @Override public void writeChars(String s) throws IOException { raf.writeChars(s); }
        @Override public void writeUTF(String str) throws IOException { raf.writeUTF(str); }
    }

    private static final class MemoryJnlpRaf implements JNLPRandomAccessFile {
        private final MuffinFileContents owner;
        private byte[] buf;
        private int pos;

        MemoryJnlpRaf(MuffinFileContents owner) {
            this.owner = owner;
            this.buf = owner.data.clone();
        }

        private void ensureCapacity(int target) {
            if (target > buf.length) {
                buf = Arrays.copyOf(buf, target);
            }
        }

        @Override public void close() { owner.replaceData(buf); }
        @Override public long length() { return buf.length; }
        @Override public long getFilePointer() { return pos; }
        @Override public int read() { return pos < buf.length ? (buf[pos++] & 0xFF) : -1; }
        @Override public int read(byte[] b) { return read(b, 0, b.length); }
        @Override public int read(byte[] b, int off, int len) {
            if (pos >= buf.length) { return -1; }
            int n = Math.min(len, buf.length - pos);
            System.arraycopy(buf, pos, b, off, n);
            pos += n;
            return n;
        }
        @Override public void seek(long p) throws IOException {
            if (p < 0) { throw new IOException("Negative seek offset"); }
            pos = (int) p;
        }
        @Override public void setLength(long newLength) {
            buf = Arrays.copyOf(buf, (int) Math.max(0L, newLength));
            if (pos > buf.length) { pos = buf.length; }
            owner.replaceData(buf);
        }
        @Override public void readFully(byte[] b) throws IOException { readFully(b, 0, b.length); }
        @Override public void readFully(byte[] b, int off, int len) throws IOException {
            if (pos + len > buf.length) { throw new EOFException(); }
            System.arraycopy(buf, pos, b, off, len);
            pos += len;
        }
        @Override public int skipBytes(int n) {
            int k = Math.max(0, Math.min(n, buf.length - pos));
            pos += k;
            return k;
        }
        @Override public boolean readBoolean() throws IOException { return readByte() != 0; }
        @Override public byte readByte() throws IOException {
            int ch = read();
            if (ch < 0) { throw new EOFException(); }
            return (byte) ch;
        }
        @Override public int readUnsignedByte() throws IOException {
            int ch = read();
            if (ch < 0) { throw new EOFException(); }
            return ch;
        }
        @Override public short readShort() throws IOException { return (short) readUnsignedShort(); }
        @Override public int readUnsignedShort() throws IOException {
            int b1 = readUnsignedByte();
            int b2 = readUnsignedByte();
            return (b1 << 8) | b2;
        }
        @Override public char readChar() throws IOException { return (char) readUnsignedShort(); }
        @Override public int readInt() throws IOException {
            return (readUnsignedByte() << 24) | (readUnsignedByte() << 16)
                    | (readUnsignedByte() << 8) | readUnsignedByte();
        }
        @Override public long readLong() throws IOException {
            return (((long) readInt()) << 32) | (readInt() & 0xFFFFFFFFL);
        }
        @Override public float readFloat() throws IOException { return Float.intBitsToFloat(readInt()); }
        @Override public double readDouble() throws IOException { return Double.longBitsToDouble(readLong()); }
        @Override public String readLine() {
            if (pos >= buf.length) { return null; }
            StringBuilder sb = new StringBuilder();
            while (pos < buf.length) {
                char c = (char) (buf[pos++] & 0xFF);
                if (c == '\n') { break; }
                if (c == '\r') {
                    if (pos < buf.length && buf[pos] == '\n') { pos++; }
                    break;
                }
                sb.append(c);
            }
            return sb.toString();
        }
        @Override public String readUTF() throws IOException {
            int utflen = readUnsignedShort();
            byte[] raw = new byte[utflen + 2];
            raw[0] = (byte) ((utflen >>> 8) & 0xFF);
            raw[1] = (byte) (utflen & 0xFF);
            readFully(raw, 2, utflen);
            return DataInputStream.readUTF(new DataInputStream(new ByteArrayInputStream(raw)));
        }
        @Override public void write(int b) {
            ensureCapacity(pos + 1);
            buf[pos++] = (byte) b;
        }
        @Override public void write(byte[] b) { write(b, 0, b.length); }
        @Override public void write(byte[] b, int off, int len) {
            ensureCapacity(pos + len);
            System.arraycopy(b, off, buf, pos, len);
            pos += len;
        }
        @Override public void writeBoolean(boolean v) { write(v ? 1 : 0); }
        @Override public void writeByte(int v) { write(v); }
        @Override public void writeShort(int v) { write((v >>> 8) & 0xFF); write(v & 0xFF); }
        @Override public void writeChar(int v) { writeShort(v); }
        @Override public void writeInt(int v) {
            write((v >>> 24) & 0xFF); write((v >>> 16) & 0xFF);
            write((v >>> 8) & 0xFF); write(v & 0xFF);
        }
        @Override public void writeLong(long v) { writeInt((int) (v >>> 32)); writeInt((int) v); }
        @Override public void writeFloat(float v) { writeInt(Float.floatToIntBits(v)); }
        @Override public void writeDouble(double v) { writeLong(Double.doubleToLongBits(v)); }
        @Override public void writeBytes(String s) {
            for (int i = 0; i < s.length(); i++) { write((byte) s.charAt(i)); }
        }
        @Override public void writeChars(String s) {
            for (int i = 0; i < s.length(); i++) { writeChar(s.charAt(i)); }
        }
        @Override public void writeUTF(String str) throws IOException {
            ByteArrayOutputStream tmp = new ByteArrayOutputStream();
            java.io.DataOutputStream dos = new java.io.DataOutputStream(tmp);
            dos.writeUTF(str);
            dos.flush();
            write(tmp.toByteArray());
        }
    }
}
