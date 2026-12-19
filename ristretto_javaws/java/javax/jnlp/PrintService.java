package javax.jnlp;

import java.awt.print.PageFormat;
import java.awt.print.Pageable;
import java.awt.print.Printable;

public interface PrintService {
    PageFormat getDefaultPage();

    PageFormat showPageFormatDialog(PageFormat page);

    boolean print(Pageable document);

    boolean print(Printable painter);
}
