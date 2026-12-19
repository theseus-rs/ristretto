package javax.jnlp;

import java.io.IOException;

public interface DownloadService2 {
    int ALL = 0;
    int APPLICATION = 1;
    int APPLET = 2;
    int EXTENSION = 3;
    int JAR = 4;
    int IMAGE = 5;
    int CLASS = 6;

    ResourceSpec[] getCachedResources(ResourceSpec spec);

    ResourceSpec[] getUpdateAvailableResources(ResourceSpec spec) throws IOException;

    final class ResourceSpec {
        private final String url;
        private final String version;
        private final int type;
        private long size;
        private long lastModified;
        private long expirationDate;

        public ResourceSpec(String url, String version, int type) {
            this.url = url;
            this.version = version;
            this.type = type;
        }

        public String getUrl() {
            return url;
        }

        public String getVersion() {
            return version;
        }

        public int getType() {
            return type;
        }

        public long getSize() {
            return size;
        }

        public void setSize(long size) {
            this.size = size;
        }

        public long getLastModified() {
            return lastModified;
        }

        public void setLastModified(long lastModified) {
            this.lastModified = lastModified;
        }

        public long getExpirationDate() {
            return expirationDate;
        }

        public void setExpirationDate(long expirationDate) {
            this.expirationDate = expirationDate;
        }
    }
}
