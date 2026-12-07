import java.awt.Rectangle;
import java.awt.geom.AffineTransform;
import java.awt.geom.Area;
import java.awt.geom.Path2D;
import java.awt.geom.Point2D;
import java.awt.geom.Rectangle2D;
import java.awt.print.Book;
import java.awt.print.PageFormat;
import java.awt.print.Paper;
import java.awt.print.Printable;

public class Test {
    public static void main(String[] args) throws Exception {
        AffineTransform tx = AffineTransform.getTranslateInstance(10.0, 20.0);
        tx.scale(2.0, 3.0);
        Point2D dst = tx.transform(new Point2D.Double(4.0, 5.0), null);
        Point2D inv = tx.createInverse().transform(dst, null);
        System.out.println("TX:" + Math.round(dst.getX()) + "," + Math.round(dst.getY())
                + "|INV:" + Math.round(inv.getX()) + "," + Math.round(inv.getY()));

        Area a1 = new Area(new Rectangle(0, 0, 10, 10));
        Area a2 = new Area(new Rectangle(5, 0, 10, 10));
        Area inter = new Area(a1);
        inter.intersect(a2);
        Rectangle2D ib = inter.getBounds2D();
        System.out.println("INTER:" + (int) ib.getX() + "," + (int) ib.getY() + "," + (int) ib.getWidth() + "," + (int) ib.getHeight());

        Area union = new Area(a1);
        union.add(a2);
        System.out.println("UNION_W:" + (int) union.getBounds2D().getWidth());

        Path2D.Double path = new Path2D.Double();
        path.moveTo(0, 0);
        path.lineTo(10, 0);
        path.lineTo(10, 10);
        path.closePath();
        System.out.println("PATH_CONTAINS:" + path.contains(8, 2) + "," + path.contains(2, 8));

        Paper paper = new Paper();
        paper.setSize(612.0, 792.0);
        paper.setImageableArea(72.0, 72.0, 468.0, 648.0);
        PageFormat pf = new PageFormat();
        pf.setPaper(paper);
        pf.setOrientation(PageFormat.LANDSCAPE);
        Book book = new Book();
        book.append(new Printable() {
            @Override
            public int print(java.awt.Graphics g, PageFormat f, int idx) { return NO_SUCH_PAGE; }
        }, pf, 3);
        System.out.println("BOOK:" + book.getNumberOfPages() + "|W:" + (int) pf.getWidth() + "|H:" + (int) pf.getHeight());
    }
}
