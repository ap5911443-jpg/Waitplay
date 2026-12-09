// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import Combine
import CryptoKit
import Foundation
import Network
import Security
import SwiftUI
import UIKit
import os

/// Manages the full lifecycle: Bonjour discovery → pairing → SSE connection → reconnection.
@MainActor
final class ConnectionManager: ObservableObject {
    private static let logger = Logger(subsystem: "com.vibeplay.mobile", category: "ConnectionManager")

    enum ConnectionState {
        case disconnected
        case discovering
        case paired
        case connected

        var displayText: String {
            switch self {
            case .disconnected: return String(localized: "Not connected")
            case .discovering: return String(localized: "Searching…")
            case .paired: return String(localized: "Paired, connecting…")
            case .connected: return String(localized: "Connected")
            }
        }

        var iconName: String {
            switch self {
            case .disconnected: return "antenna.radiowaves.left.and.right.slash"
            case .discovering: return "antenna.radiowaves.left.and.right"
            case .paired: return "link"
            case .connected: return "checkmark.circle.fill"
            }
        }

        var iconColor: SwiftUI.Color {
            switch self {
            case .disconnected: return .secondary
            case .discovering: return .orange
            case .paired: return .blue
            case .connected: return .green
            }
        }
    }

    // MARK: - Published State

    @Published private(set) var state: ConnectionState = .disconnected
    @Published var showPairing = false
    @Published private(set) var connectedMacName: String?
    @Published private(set) var recentEvents: [WatchEvent] = []
    /// User-visible error message (e.g. SSE failure, token expiry).
    @Published private(set) var connectionError: String?

    // MARK: - Notification Settings (persisted via UserDefaults)

    @Published var notifyPermissions: Bool {
        didSet { UserDefaults.standard.set(notifyPermissions, forKey: "vibeplay.notify.permissions") }
    }
    @Published var notifyQuestions: Bool {
        didSet { UserDefaults.standard.set(notifyQuestions, forKey: "vibeplay.notify.questions") }
    }
    @Published var notifyCompletions: Bool {
        didSet { UserDefaults.standard.set(notifyCompletions, forKey: "vibeplay.notify.completions") }
    }
    @Published var silentCompletions: Bool {
        didSet { UserDefaults.standard.set(silentCompletions, forKey: "vibeplay.notify.silentCompletions") }
    }

    // MARK: - Internal State

    let discovery = BonjourDiscovery()
    var notificationManager: NotificationManager?
    private var sseClient: SSEClient?
    private var resolvedURL: URL?
    private var resolutionObservation: Task<Void, Never>?
    /// Checks the relay (`verifyRelay`) and then opens the event stream; cancelled whenever the stream is torn down.
    private var connectTask: Task<Void, Never>?
    /// The pairing token. It lives in the Keychain (never in UserDefaults); this is the copy read at launch, written through on change.
    private var savedToken: String? {
        didSet {
            guard savedToken != oldValue else { return }
            if let token = savedToken {
                TokenKeychain.write(token)
            } else {
                TokenKeychain.delete()
            }
        }
    }
    private var savedMacName: String? {
        get { UserDefaults.standard.string(forKey: "vibeplay.macName") }
        set { UserDefaults.standard.set(newValue, forKey: "vibeplay.macName") }
    }
    /// The identity (`serverId`) of the paired computer: the relay returns it when pairing and announces it in its Bonjour record.
    /// The app reconnects only to a service that announces this id.
    private var savedServerID: String? {
        get { UserDefaults.standard.string(forKey: "vibeplay.serverID") }
        set { UserDefaults.standard.set(newValue, forKey: "vibeplay.serverID") }
    }
    /// The address the relay answered on when we paired (or last found it), so a cold start can reconnect without browsing.
    private var savedBaseURL: String? {
        get { UserDefaults.standard.string(forKey: "vibeplay.baseURL") }
        set { UserDefaults.standard.set(newValue, forKey: "vibeplay.baseURL") }
    }
    var pairedAt: Date? {
        get {
            let interval = UserDefaults.standard.double(forKey: "vibeplay.pairedAt")
            return interval > 0 ? Date(timeIntervalSince1970: interval) : nil
        }
        set {
            if let date = newValue {
                UserDefaults.standard.set(date.timeIntervalSince1970, forKey: "vibeplay.pairedAt")
            } else {
                UserDefaults.standard.removeObject(forKey: "vibeplay.pairedAt")
            }
        }
    }

    private var reconnectTask: Task<Void, Never>?
    private var reconnectAttempts = 0
    private var discoveryObservation: Task<Void, Never>?
    private var networkMonitor: NWPathMonitor?
    private var foregroundObserver: NSObjectProtocol?
    private var lastKnownNetworkSatisfied = true
    private static let maxRecentEvents = 50

    // MARK: - Lifecycle

    init() {
        let defaults = UserDefaults.standard
        self.notifyPermissions = defaults.object(forKey: "vibeplay.notify.permissions") as? Bool ?? true
        self.notifyQuestions = defaults.object(forKey: "vibeplay.notify.questions") as? Bool ?? true
        self.notifyCompletions = defaults.object(forKey: "vibeplay.notify.completions") as? Bool ?? true
        self.silentCompletions = defaults.object(forKey: "vibeplay.notify.silentCompletions") as? Bool ?? false

        // the token lives in the Keychain; one an older version left in UserDefaults is moved there once
        Self.moveLegacyTokenToKeychain()
        self.savedToken = TokenKeychain.read()

        // If we have a saved token but no connection, we'll try to reconnect when discovering
        if savedToken != nil {
            connectedMacName = savedMacName
            resolvedURL = savedBaseURL.flatMap { URL(string: $0) }
        }

        // Observe notification action relay for resolution posting
        observeNotificationActions()

        // Wire Watch resolution callback to post resolution back to Mac
        WatchConnectivityManager.shared.onResolution = { [weak self] requestID, action in
            Task { @MainActor [weak self] in
                guard let self else { return }
                do {
                    try await self.postResolution(requestID: requestID, action: action)
                    self.markEventResolved(requestID: requestID, action: action)
                } catch {
                    Self.logger.error("Failed to post Watch resolution: \(error.localizedDescription)")
                }
            }
        }

        // Monitor network changes for WiFi disconnect/reconnect
        startNetworkMonitor()

        // Monitor app foreground transitions
        foregroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleForegroundTransition()
            }
        }
    }

    // Note: networkMonitor and foregroundObserver are cleaned up in disconnect()
    // and when ConnectionManager is deallocated, ARC handles NWPathMonitor cancellation.

    private func startNetworkMonitor() {
        let monitor = NWPathMonitor(requiredInterfaceType: .wifi)
        monitor.pathUpdateHandler = { [weak self] path in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let wasSatisfied = self.lastKnownNetworkSatisfied
                let isSatisfied = path.status == .satisfied
                self.lastKnownNetworkSatisfied = isSatisfied

                if wasSatisfied && !isSatisfied {
                    // WiFi lost — proactively disconnect SSE
                    Self.logger.info("WiFi lost, disconnecting SSE")
                    self.tearDownSSE()
                    if self.state == .connected {
                        self.state = .paired
                        self.connectionError = String(localized: "Wi-Fi lost, waiting for the network…")
                    }
                } else if !wasSatisfied && isSatisfied && self.savedToken != nil {
                    // WiFi restored — attempt reconnect via Bonjour
                    Self.logger.info("WiFi restored, attempting reconnect")
                    self.connectionError = nil
                    self.startDiscovery()
                }
            }
        }
        monitor.start(queue: DispatchQueue(label: "com.vibeplay.mobile.network"))
        self.networkMonitor = monitor
    }

    private func handleForegroundTransition() {
        guard savedToken != nil else { return }
        // If we were connected but SSE might have been killed in background, check and reconnect
        if state == .connected {
            // SSE may have been silently disconnected — re-establish
            if sseClient == nil {
                Self.logger.info("Foreground transition: SSE client missing, reconnecting")
                connectSSE()
            }
        } else if state == .paired || state == .disconnected {
            Self.logger.info("Foreground transition: not connected, starting discovery")
            startDiscovery()
        }
    }

    private func observeNotificationActions() {
        resolutionObservation = Task { [weak self] in
            let relay = NotificationActionRelay.shared
            for await resolution in relay.$pendingResolution.values {
                guard !Task.isCancelled, let resolution else { continue }
                do {
                    try await self?.postResolution(requestID: resolution.requestID, action: resolution.action)
                    self?.markEventResolved(requestID: resolution.requestID, action: resolution.action)
                } catch {
                    Self.logger.error("Failed to post resolution from notification: \(error.localizedDescription)")
                }
            }
        }
    }

    // MARK: - Discovery

    func startDiscovery() {
        state = .discovering
        discovery.startBrowsing()

        // If we have a saved token, try auto-reconnecting when we find the Mac
        if savedToken != nil {
            observeDiscoveryForAutoReconnect()
        } else {
            showPairing = true
        }
    }

    /// Cold start with a saved pairing: reconnect to the saved address, or browse for the computer when there is none.
    func resumeIfPaired() {
        guard savedToken != nil, state == .disconnected else { return }
        if resolvedURL != nil {
            state = .paired
            connectSSE()
        } else {
            startDiscovery()
        }
    }

    func disconnect() {
        tearDownSSE()
        discovery.stopBrowsing()
        reconnectTask?.cancel()
        reconnectTask = nil
        discoveryObservation?.cancel()
        discoveryObservation = nil
        savedToken = nil
        savedMacName = nil
        savedServerID = nil
        pairedAt = nil
        savedBaseURL = nil
        resolvedURL = nil
        reconnectAttempts = 0
        connectedMacName = nil
        connectionError = nil
        recentEvents.removeAll()
        state = .disconnected
    }

    // MARK: - Pairing

    func pair(mac: DiscoveredMac, code: String) async throws {
        let url = try await resolveEndpoint(mac.endpoint)
        // `resolvedURL` is set only once the relay has paired us: a failed attempt must not redirect an existing pairing

        var request = URLRequest(url: url.appendingPathComponent("pair"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")

        let body = WatchPairRequest(code: code)
        request.httpBody = try JSONEncoder().encode(body)

        let (data, response) = try await URLSession.shared.data(for: request)

        guard let httpResponse = response as? HTTPURLResponse else {
            throw PairingError.invalidResponse
        }

        switch httpResponse.statusCode {
        case 200:
            let pairResponse = try JSONDecoder().decode(WatchPairResponse.self, from: data)
            // the service the user picked said who it is (TXT `id`): a relay that answers as someone else is not that service
            if let announced = mac.serverID, announced != pairResponse.serverId {
                throw PairingError.wrongComputer
            }
            guard BonjourDiscovery.isValidServerID(pairResponse.serverId) else {
                throw PairingError.invalidResponse
            }
            savedToken = pairResponse.token
            savedServerID = pairResponse.serverId
            resolvedURL = url
            savedBaseURL = url.absoluteString
            savedMacName = mac.name
            pairedAt = Date()
            connectedMacName = mac.name
            state = .paired
            showPairing = false
            Self.logger.info("Paired successfully with \(mac.name)")
            connectSSE()

        case 403:
            throw PairingError.invalidCode

        case 410:
            throw PairingError.codeExpired

        case 429:
            throw PairingError.tooManyAttempts

        default:
            throw PairingError.serverError(httpResponse.statusCode)
        }
    }

    // MARK: - Manual Pairing (fallback when Bonjour unavailable)

    func pairManual(host: String, port: UInt16, code: String) async throws {
        guard let url = URL(string: "http://\(host):\(port)") else {
            throw PairingError.resolutionFailed
        }
        // `resolvedURL` is set only once the relay has paired us: a failed attempt must not redirect an existing pairing

        var request = URLRequest(url: url.appendingPathComponent("pair"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")

        let body = WatchPairRequest(code: code)
        request.httpBody = try JSONEncoder().encode(body)

        let (data, response) = try await URLSession.shared.data(for: request)

        guard let httpResponse = response as? HTTPURLResponse else {
            throw PairingError.invalidResponse
        }

        switch httpResponse.statusCode {
        case 200:
            let pairResponse = try JSONDecoder().decode(WatchPairResponse.self, from: data)
            guard BonjourDiscovery.isValidServerID(pairResponse.serverId) else {
                throw PairingError.invalidResponse
            }
            savedToken = pairResponse.token
            savedServerID = pairResponse.serverId
            resolvedURL = url
            savedBaseURL = url.absoluteString
            savedMacName = host
            pairedAt = Date()
            connectedMacName = host
            state = .paired
            showPairing = false
            Self.logger.info("Paired manually with \(host):\(port)")
            connectSSE()

        case 403:
            throw PairingError.invalidCode

        case 410:
            throw PairingError.codeExpired

        case 429:
            throw PairingError.tooManyAttempts

        default:
            throw PairingError.serverError(httpResponse.statusCode)
        }
    }

    // MARK: - SSE Connection

    /// Connects the event stream, but only after the relay at the address proved that it knows the token (`verifyRelay`): the token is
    /// not sent to whatever happens to answer there.
    private func connectSSE() {
        guard let url = resolvedURL, let token = savedToken else {
            Self.logger.warning("Cannot connect SSE: missing URL or token")
            return
        }

        tearDownSSE()
        if state != .connected {
            state = .paired
        }
        connectTask = Task { [weak self] in
            guard let self else { return }
            do {
                try await self.verifyRelay(at: url, token: token)
            } catch {
                guard !Task.isCancelled else { return }
                self.handleVerificationFailure(error)
                return
            }
            guard !Task.isCancelled else { return }
            self.startSSE(url: url, token: token)
        }
    }

    /// Opens the event stream. Only `connectSSE` calls this, after the relay was verified.
    private func startSSE(url: URL, token: String) {
        let client = SSEClient(baseURL: url, token: token)
        client.onEvent = { [weak self] eventType, data in
            self?.handleSSEEvent(eventType: eventType, data: data)
        }
        client.onConnect = { [weak self] in
            self?.handleSSEConnected()
        }
        client.onDisconnect = { [weak self] in
            self?.handleSSEDisconnect()
        }
        client.onUnauthorized = { [weak self] in
            Self.logger.warning("SSE 401 — token expired")
            self?.handleTokenExpired()
        }

        self.sseClient = client
        client.connect()
        Self.logger.info("SSE connecting")
    }

    /// `GET /whoami` with a fresh nonce and no token. The relay answers with its id and, for each token it issued,
    /// `sha256("vibeplay-relay-proof\0" + token + "\0" + nonce)` in `x-relay-proof`. Only a relay that knows our token can produce the
    /// proof for it, so a program that answers at the address of the computer cannot, and gets no token from us. The very first
    /// request that carries the token (the event stream, a resolution) follows this one. (The link is plain HTTP: this stops
    /// impersonation, it does not hide traffic from someone listening on the same network.)
    private func verifyRelay(at url: URL, token: String) async throws {
        let nonce = RelayProof.makeNonce()
        var request = URLRequest(url: url.appendingPathComponent("whoami"))
        request.httpMethod = "GET"
        request.timeoutInterval = 8
        request.setValue(nonce, forHTTPHeaderField: "x-relay-nonce")

        let (data, response) = try await URLSession.shared.data(for: request)
        guard let httpResponse = response as? HTTPURLResponse,
              httpResponse.statusCode == 200,
              let whoami = try? JSONDecoder().decode(WatchWhoamiResponse.self, from: data) else {
            throw PairingError.invalidResponse
        }

        if let expectedID = savedServerID, whoami.serverId != expectedID {
            throw PairingError.wrongComputer
        }
        let expected = RelayProof.make(token: token, nonce: nonce)
        let offered = (httpResponse.value(forHTTPHeaderField: "x-relay-proof") ?? "")
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespaces) }
        guard offered.contains(expected) else {
            throw PairingError.relayUnproven
        }

        // a pairing made before ids existed learns the id here, from a relay that just proved it holds the token
        if savedServerID == nil, BonjourDiscovery.isValidServerID(whoami.serverId) {
            savedServerID = whoami.serverId
        }
    }

    /// The relay could not be verified, so the token stays on the phone.
    private func handleVerificationFailure(_ error: Error) {
        switch error {
        case PairingError.wrongComputer:
            // another computer answers at this address (or the paired one lost its identity): look for the paired one by its id
            Self.logger.warning("The relay is not the paired computer; the token was not sent")
            resolvedURL = nil
            savedBaseURL = nil
            state = .paired
            connectionError = PairingError.wrongComputer.errorDescription
            if reconnectTask == nil {
                scheduleReconnect()
            }
        case PairingError.relayUnproven:
            // the computer there no longer knows the token (restarted, pairings revoked) or is not the computer: pair again
            Self.logger.warning("The relay does not know the saved token; it was not sent")
            handleTokenExpired()
        default:
            Self.logger.info("Could not verify the relay: \(error.localizedDescription)")
            state = .paired
            connectionError = String(localized: "Connection lost, reconnecting…")
            if reconnectTask == nil {
                scheduleReconnect()
            }
        }
    }

    /// The relay accepted the stream: the reconnect loop has done its job.
    private func handleSSEConnected() {
        reconnectTask?.cancel()
        reconnectTask = nil
        reconnectAttempts = 0
        state = .connected
        connectionError = nil
        Self.logger.info("SSE connected")
    }

    /// Stops the stream without letting its callbacks start a reconnect (they are for losses we did not ask for).
    private func tearDownSSE() {
        connectTask?.cancel()
        connectTask = nil
        guard let client = sseClient else { return }
        client.onConnect = nil
        client.onDisconnect = nil
        client.onUnauthorized = nil
        client.disconnect()
        sseClient = nil
    }

    private func handleSSEEvent(eventType: String, data: Data) {
        connectionError = nil
        let decoder = JSONDecoder()

        let event: WatchEvent?

        switch eventType {
        case "permissionRequested":
            if let e = try? decoder.decode(WatchPermissionEvent.self, from: data) {
                // a reconnect makes the computer announce again what still waits
                if recentEvents.contains(where: { $0.requestID == e.requestID }) { return }
                event = .from(e)
                if notifyPermissions {
                    notificationManager?.sendPermissionNotification(e)
                }
                WatchConnectivityManager.shared.sendEvent(.permissionRequest(.init(
                    requestID: e.requestID, sessionID: e.sessionID, agentTool: e.agentTool,
                    title: e.title, summary: e.summary, workingDirectory: e.workingDirectory, truncated: e.truncated
                )))
                Self.logger.info("Permission requested: \(e.title)")
            } else {
                event = nil
            }

        case "questionAsked":
            if let e = try? decoder.decode(WatchQuestionEvent.self, from: data) {
                if recentEvents.contains(where: { $0.requestID == e.requestID }) { return }
                event = .from(e)
                if notifyQuestions {
                    notificationManager?.sendQuestionNotification(e)
                }
                WatchConnectivityManager.shared.sendEvent(.question(.init(
                    requestID: e.requestID, sessionID: e.sessionID, agentTool: e.agentTool,
                    title: e.title, options: e.options
                )))
                Self.logger.info("Question asked: \(e.title)")
            } else {
                event = nil
            }

        case "sessionCompleted":
            if let e = try? decoder.decode(WatchCompletionEvent.self, from: data) {
                event = .from(e)
                if notifyCompletions {
                    notificationManager?.sendCompletionNotification(e, silent: silentCompletions)
                }
                WatchConnectivityManager.shared.sendEvent(.sessionCompleted(.init(
                    sessionID: e.sessionID, agentTool: e.agentTool, summary: e.summary
                )))
                Self.logger.info("Session completed: \(e.summary)")
            } else {
                event = nil
            }

        case "actionableStateResolved":
            if let e = try? decoder.decode(WatchResolvedEvent.self, from: data) {
                handleRemoteResolution(e)
                WatchConnectivityManager.shared.sendEvent(.resolved(requestID: e.requestID))
                Self.logger.info("Remote resolution for request \(e.requestID)")
            }
            event = nil

        default:
            Self.logger.debug("Unknown SSE event type: \(eventType)")
            event = nil
        }

        if let event {
            recentEvents.insert(event, at: 0)
            if recentEvents.count > Self.maxRecentEvents {
                recentEvents = Array(recentEvents.prefix(Self.maxRecentEvents))
            }
        }
    }

    private func handleSSEDisconnect() {
        guard state == .connected || state == .paired else { return }
        state = .paired
        connectionError = String(localized: "Connection lost, reconnecting…")
        Self.logger.info("SSE disconnected, will attempt reconnect")
        if reconnectTask == nil {
            scheduleReconnect()
        }
    }

    // MARK: - Resolution Handling

    /// Called when Mac reports that an actionable request was resolved (e.g. user acted on Mac).
    /// Clears the corresponding notification and marks the event as resolved in the UI.
    private func handleRemoteResolution(_ event: WatchResolvedEvent) {
        notificationManager?.removeNotification(forRequestID: event.requestID)
        notificationManager?.removeQuestionCategory(forRequestID: event.requestID)
        markEventResolved(requestID: event.requestID)
    }

    /// Marks a recent event as resolved by requestID.
    func markEventResolved(requestID: String, action: String? = nil) {
        if let index = recentEvents.firstIndex(where: { $0.requestID == requestID }) {
            recentEvents[index].isResolved = true
            recentEvents[index].resolvedAt = Date()
            recentEvents[index].resolvedAction = action
        }
    }

    // MARK: - Reconnection

    private func scheduleReconnect() {
        reconnectTask?.cancel()
        reconnectTask = Task { [weak self] in
            var delay: UInt64 = 2_000_000_000 // 2 seconds initial
            let maxDelay: UInt64 = 30_000_000_000 // 30 seconds max

            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: delay)
                guard !Task.isCancelled else { return }

                Self.logger.info("Attempting SSE reconnect...")
                await self?.retryConnection()

                // Exponential backoff
                delay = min(delay * 2, maxDelay)
            }
        }
    }

    /// One reconnect attempt. Every third one also browses for the computer again: its address may have changed (DHCP, another
    /// network). A computer paired by typed address has nothing to browse for.
    private func retryConnection() {
        reconnectAttempts += 1
        if reconnectAttempts % 3 == 0, resolvedURL?.host != savedMacName {
            discovery.startBrowsing()
            observeDiscoveryForAutoReconnect()
        }
        connectSSE()
    }

    /// Reconnects to the paired computer, recognised by the id its Bonjour record carries. A service that only has the same name is not it.
    private func observeDiscoveryForAutoReconnect() {
        discoveryObservation?.cancel()
        discoveryObservation = Task { [weak self] in
            guard let self else { return }
            // Observe discoveredMacs changes via Combine instead of polling
            for await macs in self.discovery.$discoveredMacs.values {
                guard !Task.isCancelled else { return }
                guard let serverID = self.savedServerID else { continue }

                if let mac = macs.first(where: { $0.serverID == serverID }) {
                    Self.logger.info("Auto-reconnecting to \(mac.name)")
                    do {
                        let url = try await self.resolveEndpoint(mac.endpoint)
                        self.resolvedURL = url
                        self.savedBaseURL = url.absoluteString
                        self.savedMacName = mac.name
                        self.connectedMacName = mac.name
                        self.state = .paired
                        self.connectSSE()
                        return
                    } catch {
                        Self.logger.warning("Failed to resolve endpoint: \(error.localizedDescription)")
                    }
                }
            }
        }
    }

    // MARK: - Endpoint Resolution

    /// Resolves a Bonjour NWEndpoint to an HTTP URL by briefly connecting to extract the IP and port.
    private func resolveEndpoint(_ endpoint: NWEndpoint) async throws -> URL {
        try await withCheckedThrowingContinuation { continuation in
            var resumed = false
            let connection = NWConnection(to: endpoint, using: .tcp)

            connection.stateUpdateHandler = { state in
                guard !resumed else { return }

                switch state {
                case .ready:
                    defer { connection.cancel() }
                    guard let remote = connection.currentPath?.remoteEndpoint,
                          case let .hostPort(host, port) = remote else {
                        resumed = true
                        continuation.resume(throwing: PairingError.resolutionFailed)
                        return
                    }

                    let hostString: String
                    switch host {
                    case let .ipv4(addr): hostString = "\(addr)"
                    case let .ipv6(addr): hostString = "[\(addr)]"
                    case let .name(name, _): hostString = name
                    @unknown default: hostString = "\(host)"
                    }

                    guard let url = URL(string: "http://\(hostString):\(port.rawValue)") else {
                        resumed = true
                        continuation.resume(throwing: PairingError.resolutionFailed)
                        return
                    }
                    resumed = true
                    continuation.resume(returning: url)

                case let .failed(error):
                    connection.cancel()
                    resumed = true
                    continuation.resume(throwing: error)

                default:
                    break
                }
            }
            connection.start(queue: .global())
        }
    }

    // MARK: - Resolution (post action back to Mac)

    func postResolution(requestID: String, action: String) async throws {
        guard let url = resolvedURL, let token = savedToken else {
            throw PairingError.notConnected
        }

        // the token goes only to a relay that has just proved that it knows it
        do {
            try await verifyRelay(at: url, token: token)
        } catch PairingError.relayUnproven {
            handleTokenExpired()
            throw PairingError.tokenExpired
        }

        var request = URLRequest(url: url.appendingPathComponent("resolution"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

        let body = WatchResolutionRequest(requestID: requestID, action: action)
        request.httpBody = try JSONEncoder().encode(body)

        let (data, response) = try await URLSession.shared.data(for: request)
        guard let httpResponse = response as? HTTPURLResponse else {
            throw PairingError.invalidResponse
        }

        switch httpResponse.statusCode {
        case 200:
            Self.logger.info("Resolution posted: \(requestID) → \(action)")
        case 404:
            // Already answered (on the computer, or from another device): nothing left to do but show it as handled
            Self.logger.info("Resolution not needed, request \(requestID) is gone")
            notificationManager?.removeNotification(forRequestID: requestID)
            notificationManager?.removeQuestionCategory(forRequestID: requestID)
            markEventResolved(requestID: requestID)
            throw PairingError.requestGone
        case 409:
            // e.g. an Allow for a request that was shortened on the phone: the relay says what to do instead
            throw PairingError.answerRefused((try? JSONDecoder().decode(WatchErrorResponse.self, from: data))?.error)
        case 401:
            // Token expired or revoked — clear credentials and prompt re-pairing
            Self.logger.warning("Token expired (401), clearing credentials")
            handleTokenExpired()
            throw PairingError.tokenExpired
        default:
            throw PairingError.serverError(httpResponse.statusCode)
        }
    }

    /// Handle token expiry: disconnect SSE, clear saved token, update UI.
    private func handleTokenExpired() {
        tearDownSSE()
        reconnectTask?.cancel()
        reconnectTask = nil
        savedToken = nil
        state = .disconnected
        connectionError = String(localized: "Pairing expired, please pair again")
    }

    /// Moves a token an older version kept in UserDefaults into the Keychain, then removes the plain copy.
    private static func moveLegacyTokenToKeychain() {
        let defaults = UserDefaults.standard
        guard let legacy = defaults.string(forKey: "vibeplay.token") else { return }
        if TokenKeychain.read() != nil || TokenKeychain.write(legacy) {
            defaults.removeObject(forKey: "vibeplay.token")
        }
    }
}

// MARK: - Errors

enum PairingError: LocalizedError {
    case invalidCode
    case codeExpired
    case invalidResponse
    case serverError(Int)
    case resolutionFailed
    case notConnected
    case tokenExpired
    case tooManyAttempts
    case requestGone
    case wrongComputer
    case relayUnproven
    case answerRefused(String?)

    var errorDescription: String? {
        switch self {
        case .invalidCode: return String(localized: "Wrong pairing code, check it and try again")
        case .codeExpired: return String(localized: "The pairing code expired. Refresh it in Vibe Play on your computer and enter the new one.")
        case .invalidResponse: return String(localized: "Unexpected response from the computer")
        case let .serverError(code): return String(localized: "Server error (\(code))")
        case .resolutionFailed: return String(localized: "Could not find the computer's address")
        case .notConnected: return String(localized: "Not connected to a computer")
        case .tokenExpired: return String(localized: "Pairing expired, please pair again")
        case .tooManyAttempts: return String(localized: "Too many wrong codes. Wait a moment, then try again.")
        case .requestGone: return String(localized: "That request was already answered")
        case .wrongComputer: return String(localized: "That is not the computer you paired with. If you revoked pairings on it, pair again.")
        case .relayUnproven: return String(localized: "The computer does not recognise this pairing. Pair again.")
        case let .answerRefused(message): return message ?? String(localized: "The computer did not accept that answer")
        }
    }
}

// MARK: - Token storage and relay proof

/// The pairing token in the Keychain: this device only, readable after the first unlock (a notification action may need it with the
/// phone locked again).
enum TokenKeychain {
    private static let service = "com.vibeplay.mobile.pairing"
    private static let account = "token"

    private static func baseQuery() -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }

    static func read() -> String? {
        var query = baseQuery()
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &item) == errSecSuccess,
              let data = item as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    /// Stores `token`, replacing the one stored; false when the Keychain refused.
    @discardableResult
    static func write(_ token: String) -> Bool {
        let data = Data(token.utf8)
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let updated = SecItemUpdate(baseQuery() as CFDictionary, attributes as CFDictionary)
        if updated == errSecSuccess { return true }
        guard updated == errSecItemNotFound else { return false }
        var item = baseQuery()
        item[kSecValueData as String] = data
        item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        return SecItemAdd(item as CFDictionary, nil) == errSecSuccess
    }

    static func delete() {
        _ = SecItemDelete(baseQuery() as CFDictionary)
    }
}

/// The relay's proof that it knows a token (`GET /whoami`, `x-relay-proof`); the same hash `watch.rs` computes in `relay_proof`.
enum RelayProof {
    /// 32 hex digits from a random UUID: letters and digits only, as the relay requires of a nonce.
    static func makeNonce() -> String {
        UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
    }

    /// `sha256("vibeplay-relay-proof\0" + token + "\0" + nonce)` in lower-case hex.
    static func make(token: String, nonce: String) -> String {
        var message = Array("vibeplay-relay-proof".utf8)
        message.append(0)
        message.append(contentsOf: Array(token.utf8))
        message.append(0)
        message.append(contentsOf: Array(nonce.utf8))
        return SHA256.hash(data: message).map { String(format: "%02x", $0) }.joined()
    }
}
