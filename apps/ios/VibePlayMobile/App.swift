// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import SwiftUI
import UserNotifications

@main
struct VibePlayMobileApp: App {
    @StateObject private var connectionManager = ConnectionManager()
    @StateObject private var notificationManager = NotificationManager()

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(connectionManager)
                .environmentObject(notificationManager)
                .task {
                    // Request notification permission on first launch
                    await notificationManager.requestAuthorization()

                    // Set the notification center delegate for foreground display and action handling
                    UNUserNotificationCenter.current().delegate = notificationManager

                    // Wire notification manager into connection manager
                    connectionManager.notificationManager = notificationManager

                    // Activate WatchConnectivity session
                    WatchConnectivityManager.shared.activate()

                    // A saved pairing reconnects by itself
                    connectionManager.resumeIfPaired()
                }
        }
    }
}
