// Portions ported from Open Island (https://github.com/Octane0411/open-vibe-island), Copyright (C) Octane0411 and contributors, GPL-3.0.
import Foundation

/// iPhone -> Watch
enum WatchMessage: Codable, Sendable {
    case permissionRequest(PermissionPayload)
    case question(QuestionPayload)
    case sessionCompleted(CompletionPayload)
    case resolved(requestID: String)  // answered on the computer: tells the Watch to clear its card

    struct PermissionPayload: Codable, Sendable {
        let requestID: String
        let sessionID: String
        let agentTool: String
        let title: String
        let summary: String
        let workingDirectory: String?
        /// The summary shows only the start of the request: the Watch offers no Allow for it.
        let truncated: Bool
    }

    struct QuestionPayload: Codable, Sendable {
        let requestID: String
        let sessionID: String
        let agentTool: String
        let title: String
        let options: [String]
    }

    struct CompletionPayload: Codable, Sendable {
        let sessionID: String
        let agentTool: String
        let summary: String
    }
}

/// Watch -> iPhone
enum WatchResponse: Codable, Sendable {
    case resolution(requestID: String, action: String)
}
