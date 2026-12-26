/**
 * Whether the agent ever tells sums without the gaps in them. Each piece that is added
 * here has a gap, one byte sent and two received. Pieces are added as long as this
 * looks, and only a look that finds new ones counts.
 */
public final class TotalsCheck {
    private static final int LOOKS = 10_000;
    private static final long LIMIT_NS = 30_000_000_000L;

    public static void main(String[] arguments) {
        Thread adding = new Thread(() -> {
            while (true) {
                NetAgent.Totals.add(1, 2, true);
            }
        });
        // Ends with this, also if this fails.
        adding.setDaemon(true);
        adding.start();
        long start = System.nanoTime();
        long last = 0;
        int looks = 0;
        while (looks < LOOKS && System.nanoTime() - start < LIMIT_NS) {
            String told = NetAgent.Totals.told();
            String[] parts = told.split(" ");
            long sent = Long.parseLong(parts[0]);
            long gaps = parts.length == 4 ? Long.parseLong(parts[3]) : 0;
            if (gaps != sent || Long.parseLong(parts[1]) != 2 * sent) {
                throw new AssertionError(told);
            }
            if (sent != last && last != 0) {
                looks++;
            }
            last = sent;
        }
        if (looks == 0) {
            throw new AssertionError("nothing was added while this looked");
        }
        System.out.println(looks + " looks while pieces were added");
    }
}
