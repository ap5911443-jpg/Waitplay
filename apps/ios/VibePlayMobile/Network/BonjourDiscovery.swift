// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import Foundation
import Network
import os

/// Discovered Mac running Vibe Play.
struct DiscoveredMac: Identifiable, Hashable {
    let id: String          // NWBrowser.Result identifier
    let name: String        // Human-readable Mac name from Bonjour TXT or service name
    let endpoint: NWEndpoint
    /// The relay's identity from the TXT record (`id`); nil when the service does not announce a valid one.
    let serverID: String?

    func hash(into hasher: inout Hasher) {
        hasher.combine(id)
    }

    static func == (lhs: DiscoveredMac, rhs: DiscoveredMac) -> Bool {
        lhs.id == rhs.id && lhs.serverID == rhs.serverID
    }
}

/// Uses NWBrowser to discover macOS instances advertising `_vibeplay-watch._tcp`.
@MainActor
final class BonjourDiscovery: ObservableObject {
    private static let logger = Logger(subsystem: "com.vibeplay.mobile", category: "BonjourDiscovery")
    private static let serviceType = "_vibeplay-watch._tcp"

    @Published private(set) var discoveredMacs: [DiscoveredMac] = []
    @Published private(set) var isSearching = false

    private var browser: NWBrowser?

    func startBrowsing() {
        stopBrowsing()

        let params = NWParameters()
        params.includePeerToPeer = true

        // `bonjourWithTXTRecord` so that every result carries the record (the relay's `id` is in it)
        let browser = NWBrowser(for: .bonjourWithTXTRecord(type: Self.serviceType, domain: nil), using: params)

        browser.stateUpdateHandler = { [weak self] state in
            Task { @MainActor [weak self] in
                switch state {
                case .ready:
                    self?.isSearching = true
                    Self.logger.info("Bonjour browser ready")
                case let .failed(error):
                    Self.logger.error("Bonjour browser failed: \(error.localizedDescription)")
                    self?.isSearching = false
                case .cancelled:
                    self?.isSearching = false
                default:
                    break
                }
            }
        }

        browser.browseResultsChangedHandler = { [weak self] results, _ in
            Task { @MainActor [weak self] in
                self?.updateDiscoveredMacs(from: results)
            }
        }

        browser.start(queue: .main)
        self.browser = browser
    }

    func stopBrowsing() {
        browser?.cancel()
        browser = nil
        isSearching = false
        discoveredMacs = []
    }

    /// A server id is 32 lower-case hex digits.
    static func isValidServerID(_ id: String) -> Bool {
        id.utf8.count == 32 && id.utf8.allSatisfy { ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x61 && $0 <= 0x66) }
    }

    // MARK: - Private

    private func updateDiscoveredMacs(from results: Set<NWBrowser.Result>) {
        discoveredMacs = results.compactMap { result in
            let name: String
            let id: String

            switch result.endpoint {
            case let .service(serviceName, serviceType, domain, _):
                name = serviceName
                // Use full service identity to avoid collisions when multiple Macs share a name
                id = "\(serviceName).\(serviceType).\(domain ?? "local")"
            default:
                name = String(localized: "Unknown computer")
                id = "\(result.endpoint)"
            }

            var serverID: String?
            if case let .bonjour(record) = result.metadata, let announced = record["id"], Self.isValidServerID(announced) {
                serverID = announced
            }

            return DiscoveredMac(id: id, name: name, endpoint: result.endpoint, serverID: serverID)
        }

        Self.logger.info("Discovered \(self.discoveredMacs.count) Mac(s)")
    }
}
