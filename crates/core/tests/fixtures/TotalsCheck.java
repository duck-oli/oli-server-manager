/**
 * Whether the agent ever tells sums without the gaps in them. Each piece that is added
 * here has a gap, one byte sent and two received.
 */
public final class TotalsCheck {
    private static final int PIECES = 3_000_000;

    public static void main(String[] arguments) throws Exception {
        Thread adding = new Thread(() -> {
            for (int piece = 0; piece < PIECES; piece++) {
                NetAgent.Totals.add(1, 2, true);
            }
        });
        adding.start();
        long looks = 0;
        while (adding.isAlive()) {
            String told = NetAgent.Totals.told();
            String[] parts = told.split(" ");
            long sent = Long.parseLong(parts[0]);
            long gaps = parts.length == 4 ? Long.parseLong(parts[3]) : 0;
            if (gaps != sent || Long.parseLong(parts[1]) != 2 * sent) {
                throw new AssertionError(told);
            }
            looks++;
        }
        System.out.println(looks + " looks");
    }
}
