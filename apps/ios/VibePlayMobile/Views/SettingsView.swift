// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import SwiftUI

struct SettingsView: View {
    @EnvironmentObject var connectionManager: ConnectionManager

    var body: some View {
        Form {
            notificationSettingsSection
            deviceSection
            dangerSection
        }
        .navigationTitle("Settings")
        .navigationBarTitleDisplayMode(.inline)
    }

    // MARK: - Notification Settings

    @ViewBuilder
    private var notificationSettingsSection: some View {
        Section("Notify me about") {
            Toggle(isOn: $connectionManager.notifyPermissions) {
                Label("Permission request", systemImage: "lock.shield")
            }
            Toggle(isOn: $connectionManager.notifyQuestions) {
                Label("Question", systemImage: "questionmark.bubble")
            }
            Toggle(isOn: $connectionManager.notifyCompletions) {
                Label("Completion notices", systemImage: "checkmark.circle")
            }
        }

        Section {
            Toggle(isOn: $connectionManager.silentCompletions) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Silent mode")
                    Text("Completion notices play no sound")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .disabled(!connectionManager.notifyCompletions)
        } header: {
            Text("Sound")
        }
    }

    // MARK: - Device Info

    @ViewBuilder
    private var deviceSection: some View {
        Section("Paired computer") {
            if let macName = connectionManager.connectedMacName {
                HStack {
                    Label {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(macName)
                                .font(.body)
                            if let pairedAt = connectionManager.pairedAt {
                                Text("Paired: \(pairedAt, style: .date)")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    } icon: {
                        Image(systemName: "desktopcomputer")
                            .foregroundStyle(.blue)
                    }

                    Spacer()

                    connectionStatusBadge
                }
            } else {
                HStack {
                    Image(systemName: "desktopcomputer")
                        .foregroundStyle(.secondary)
                    Text("Not paired")
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    @ViewBuilder
    private var connectionStatusBadge: some View {
        switch connectionManager.state {
        case .connected:
            HStack(spacing: 4) {
                Circle()
                    .fill(.green)
                    .frame(width: 7, height: 7)
                Text("Connected")
                    .font(.caption)
                    .foregroundStyle(.green)
            }
        case .paired:
            HStack(spacing: 4) {
                ProgressView()
                    .controlSize(.mini)
                Text("Connecting")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        case .discovering:
            HStack(spacing: 4) {
                ProgressView()
                    .controlSize(.mini)
                Text("Searching")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
        case .disconnected:
            HStack(spacing: 4) {
                Circle()
                    .fill(.red)
                    .frame(width: 7, height: 7)
                Text("Offline")
                    .font(.caption)
                    .foregroundStyle(.red)
            }
        }
    }

    // MARK: - Danger Zone

    @ViewBuilder
    private var dangerSection: some View {
        Section {
            if connectionManager.connectedMacName != nil {
                Button(role: .destructive) {
                    connectionManager.disconnect()
                } label: {
                    Label("Disconnect and unpair", systemImage: "xmark.circle")
                }
            }

            Button {
                connectionManager.startDiscovery()
            } label: {
                Label("Search for the computer again", systemImage: "arrow.clockwise")
            }
        }
    }
}
