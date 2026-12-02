// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import SwiftUI

struct PairingView: View {
    @EnvironmentObject var connectionManager: ConnectionManager
    @Environment(\.dismiss) private var dismiss
    @State private var selectedMac: DiscoveredMac?
    @State private var pairingCode = ""
    @State private var isPairing = false
    @State private var errorMessage: String?
    @State private var showManualEntry = false
    @State private var manualHost = ""
    @State private var manualPort = "3151"
    @State private var manualCode = ""
    @State private var manualError: String?
    @State private var isManualPairing = false

    var body: some View {
        NavigationStack {
            Group {
                if selectedMac == nil {
                    macListView
                } else {
                    codeInputView
                }
            }
            .navigationTitle("Pair a computer")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        connectionManager.discovery.stopBrowsing()
                        dismiss()
                    }
                }
            }
        }
        .onAppear {
            connectionManager.discovery.startBrowsing()
        }
    }

    // MARK: - Mac List

    @ViewBuilder
    private var macListView: some View {
        List {
            if connectionManager.discovery.isSearching {
                Section {
                    HStack {
                        ProgressView()
                            .padding(.trailing, 8)
                        Text("Searching your network for computers…")
                            .foregroundStyle(.secondary)
                    }
                }
            }

            if !connectionManager.discovery.discoveredMacs.isEmpty {
                Section("Computers found") {
                    ForEach(connectionManager.discovery.discoveredMacs) { mac in
                        Button {
                            selectedMac = mac
                        } label: {
                            HStack {
                                Image(systemName: "desktopcomputer")
                                    .foregroundStyle(.blue)
                                    .frame(width: 32)

                                VStack(alignment: .leading) {
                                    Text(mac.name)
                                        .font(.body)
                                        .foregroundStyle(.primary)
                                }

                                Spacer()

                                Image(systemName: "chevron.right")
                                    .foregroundStyle(.tertiary)
                            }
                        }
                    }
                }
            }

            if !connectionManager.discovery.isSearching && connectionManager.discovery.discoveredMacs.isEmpty {
                Section {
                    VStack(spacing: 12) {
                        Image(systemName: "wifi.slash")
                            .font(.largeTitle)
                            .foregroundStyle(.secondary)

                        Text("No computer found")
                            .font(.headline)

                        Text("Make sure Vibe Play is running on your computer with Watch notifications turned on, and that the computer and your iPhone are on the same Wi-Fi network.")
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)

                        Button("Search again") {
                            connectionManager.discovery.startBrowsing()
                        }
                        .buttonStyle(.bordered)
                    }
                    .padding(.vertical, 20)
                    .frame(maxWidth: .infinity)
                }
            }

            Section {
                Button {
                    showManualEntry = true
                } label: {
                    HStack {
                        Image(systemName: "keyboard")
                            .foregroundStyle(.orange)
                            .frame(width: 32)
                        Text("Enter an IP address")
                    }
                }
            }
        }
        .sheet(isPresented: $showManualEntry) {
            manualEntrySheet
        }
    }

    // MARK: - Manual Entry Sheet

    private var manualEntrySheet: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("IP address", text: $manualHost)
                        .keyboardType(.decimalPad)
                    TextField("Port", text: $manualPort)
                        .keyboardType(.numberPad)
                    TextField("4-digit pairing code", text: $manualCode)
                        .keyboardType(.numberPad)
                        .onChange(of: manualCode) { _, newValue in
                            let filtered = String(newValue.filter(\.isNumber).prefix(4))
                            if filtered != newValue {
                                manualCode = filtered
                            }
                        }
                } footer: {
                    Text("When Bonjour can't find the computer (hotspots, client isolation), enter its IP address and port. Vibe Play shows both in Settings > Watch.")
                }

                if let manualError {
                    Section {
                        Text(manualError)
                            .foregroundStyle(.red)
                            .font(.subheadline)
                    }
                }

                Section {
                    Button {
                        performManualPairing()
                    } label: {
                        if isManualPairing {
                            HStack {
                                Spacer()
                                ProgressView()
                                Spacer()
                            }
                        } else {
                            Text("Connect and pair")
                                .frame(maxWidth: .infinity)
                        }
                    }
                    .disabled(manualHost.isEmpty || manualCode.count != 4 || isManualPairing)
                }
            }
            .navigationTitle("Manual connection")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        showManualEntry = false
                    }
                }
            }
        }
    }

    // MARK: - Manual Pairing

    private func performManualPairing() {
        guard let port = UInt16(manualPort) else {
            manualError = String(localized: "Invalid port")
            return
        }
        isManualPairing = true
        manualError = nil

        Task {
            do {
                try await connectionManager.pairManual(host: manualHost.trimmingCharacters(in: .whitespaces), port: port, code: manualCode)
                showManualEntry = false
            } catch {
                manualError = error.localizedDescription
                manualCode = ""
            }
            isManualPairing = false
        }
    }

    // MARK: - Code Input

    @ViewBuilder
    private var codeInputView: some View {
        VStack(spacing: 32) {
            VStack(spacing: 8) {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 40))
                    .foregroundStyle(.blue)

                Text(selectedMac?.name ?? String(localized: "Computer"))
                    .font(.title3)
                    .fontWeight(.medium)
            }

            VStack(spacing: 12) {
                Text("Enter the 4-digit code shown in Vibe Play on your computer")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)

                TextField("0000", text: $pairingCode)
                    .keyboardType(.numberPad)
                    .font(.system(size: 36, weight: .bold, design: .monospaced))
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: 200)
                    .textFieldStyle(.roundedBorder)
                    .onChange(of: pairingCode) { _, newValue in
                        // Limit to 4 digits
                        let filtered = String(newValue.filter(\.isNumber).prefix(4))
                        if filtered != newValue {
                            pairingCode = filtered
                        }
                    }
            }

            if let errorMessage {
                Text(errorMessage)
                    .font(.subheadline)
                    .foregroundStyle(.red)
            }

            Button {
                performPairing()
            } label: {
                if isPairing {
                    ProgressView()
                        .frame(maxWidth: .infinity)
                } else {
                    Text("Pair")
                        .frame(maxWidth: .infinity)
                }
            }
            .buttonStyle(.borderedProminent)
            .disabled(pairingCode.count != 4 || isPairing)
            .padding(.horizontal, 40)

            Button("Choose another computer") {
                selectedMac = nil
                pairingCode = ""
                errorMessage = nil
            }
            .foregroundStyle(.secondary)

            Spacer()
        }
        .padding(.top, 40)
    }

    // MARK: - Pairing

    private func performPairing() {
        guard let mac = selectedMac else { return }
        isPairing = true
        errorMessage = nil

        Task {
            do {
                try await connectionManager.pair(mac: mac, code: pairingCode)
            } catch {
                errorMessage = error.localizedDescription
                pairingCode = ""
            }
            isPairing = false
        }
    }
}
