package zombie.characters;

public enum CheatType {
    FLYING("Fly", Capability.FLY, true),
    SHINING("Shine", Capability.SHINE, false);

    CheatType(String tooltip, Capability needed, boolean onGrant) {
    }
}
