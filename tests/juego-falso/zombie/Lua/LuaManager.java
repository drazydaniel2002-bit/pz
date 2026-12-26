package zombie.Lua;

import java.util.HashSet;
import zombie.characters.Mood;

public final class LuaManager {
    public static final class GlobalObject {
        public static int getNothing() {
            return 0;
        }
    }

    public static final class Exposer {
        private final HashSet<Class<?>> exposed = new HashSet<>();

        public void exposeAll() {
            this.exposed.add(Mood.class);
            this.exposed.add(GameFile.class);
            this.exposed.add(zombie.Pace.class);
        }
    }
}
