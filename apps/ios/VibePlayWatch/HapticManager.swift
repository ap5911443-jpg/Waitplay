// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import WatchKit

enum HapticManager {
    static func play(for message: WatchMessage) {
        switch message {
        case .permissionRequest:
            WKInterfaceDevice.current().play(.notification)
        case .question:
            WKInterfaceDevice.current().play(.directionUp)
        case .sessionCompleted:
            WKInterfaceDevice.current().play(.success)
        case .resolved:
            break
        }
    }

    static func playConfirmation() {
        WKInterfaceDevice.current().play(.click)
    }
}
