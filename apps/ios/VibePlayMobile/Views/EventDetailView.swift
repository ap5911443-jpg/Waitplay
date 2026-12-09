// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import SwiftUI

struct EventDetailView: View {
    let event: WatchEvent
    @EnvironmentObject var connectionManager: ConnectionManager

    var body: some View {
        List {
            headerSection
            detailSection

            if !event.isResolved, event.requestID != nil {
                actionSection
            }

            if event.isResolved {
                resolutionSection
            }

            metadataSection
        }
        .listStyle(.insetGrouped)
        .navigationTitle("Event details")
        .navigationBarTitleDisplayMode(.inline)
    }

    // MARK: - Header

    @ViewBuilder
    private var headerSection: some View {
        Section {
            VStack(spacing: 12) {
                ZStack {
                    Circle()
                        .fill(event.isResolved ? Color.green.opacity(0.15) : event.iconColor.opacity(0.15))
                        .frame(width: 56, height: 56)
                    Image(systemName: event.isResolved ? "checkmark.circle.fill" : event.iconName)
                        .font(.system(size: 26))
                        .foregroundStyle(event.isResolved ? .green : event.iconColor)
                }

                Text(event.title)
                    .font(.headline)
                    .multilineTextAlignment(.center)

                HStack(spacing: 8) {
                    Text(event.agentTool)
                        .font(.caption)
                        .foregroundStyle(.blue)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .background(.blue.opacity(0.1), in: Capsule())

                    Text(eventTypeLabel)
                        .font(.caption)
                        .foregroundStyle(event.iconColor)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .background(event.iconColor.opacity(0.1), in: Capsule())

                    if event.isResolved {
                        Text("Handled")
                            .font(.caption)
                            .foregroundStyle(.green)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 2)
                            .background(.green.opacity(0.1), in: Capsule())
                    }
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
        }
    }

    // MARK: - Detail Content

    @ViewBuilder
    private var detailSection: some View {
        switch event.kind {
        case let .permissionRequested(title, summary, _, primaryAction, secondaryAction):
            Section("Permission request") {
                LabeledContent("Action", value: title)
                LabeledContent("Summary", value: summary)
                if let dir = event.workingDirectory {
                    LabeledContent("Folder", value: dir)
                }
                HStack {
                    Text("Available actions")
                    Spacer()
                    if !event.isTruncated {
                        Text(primaryAction)
                            .foregroundStyle(.green)
                        Text("/")
                            .foregroundStyle(.secondary)
                    }
                    Text(secondaryAction)
                        .foregroundStyle(.red)
                }
                if event.isTruncated {
                    Text("This request was shortened. Allow it on your computer; you can still deny it here.")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }

        case let .questionAsked(title, options, _):
            Section("Question") {
                Text(title)
                    .font(.body)
            }
            if !options.isEmpty {
                Section("Options") {
                    ForEach(Array(options.enumerated()), id: \.offset) { _, option in
                        Text(option)
                    }
                }
            }

        case let .sessionCompleted(summary):
            Section("Completion summary") {
                Text(summary)
                    .font(.body)
            }
        }
    }

    // MARK: - Actions (for unresolved actionable events)

    @ViewBuilder
    private var actionSection: some View {
        Section {
            switch event.kind {
            case let .permissionRequested(_, _, requestID, primaryAction, secondaryAction):
                if !event.isTruncated {
                    Button {
                        postResolution(requestID: requestID, action: primaryAction.lowercased())
                    } label: {
                        Label(primaryAction, systemImage: "checkmark.circle")
                    }
                }

                Button(role: .destructive) {
                    postResolution(requestID: requestID, action: secondaryAction.lowercased())
                } label: {
                    Label(secondaryAction, systemImage: "xmark.circle")
                }

            case let .questionAsked(_, options, requestID):
                ForEach(Array(options.enumerated()), id: \.offset) { _, option in
                    Button {
                        postResolution(requestID: requestID, action: option)
                    } label: {
                        Label(option, systemImage: "arrow.right.circle")
                    }
                }

            case .sessionCompleted:
                EmptyView()
            }
        } header: {
            Text("Action")
        }
    }

    // MARK: - Resolution Info

    @ViewBuilder
    private var resolutionSection: some View {
        Section("Result") {
            if let action = event.resolvedAction {
                LabeledContent("Action", value: action)
            }
            if let resolvedAt = event.resolvedAt {
                LabeledContent("Handled at") {
                    Text(resolvedAt, style: .relative)
                        .foregroundStyle(.secondary)
                    + Text(" ago")
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    // MARK: - Metadata

    @ViewBuilder
    private var metadataSection: some View {
        Section("Details") {
            LabeledContent("Session ID") {
                Text(event.sessionID)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            LabeledContent("Time") {
                Text(event.timestamp, format: .dateTime)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    // MARK: - Helpers

    private var eventTypeLabel: String {
        switch event.kind {
        case .permissionRequested: return String(localized: "Permission request")
        case .questionAsked: return String(localized: "Question")
        case .sessionCompleted: return String(localized: "Task completed")
        }
    }

    private func postResolution(requestID: String, action: String) {
        Task {
            do {
                try await connectionManager.postResolution(requestID: requestID, action: action)
                connectionManager.markEventResolved(requestID: requestID, action: action)
            } catch {
                // Error is handled via connectionError
            }
        }
    }
}
