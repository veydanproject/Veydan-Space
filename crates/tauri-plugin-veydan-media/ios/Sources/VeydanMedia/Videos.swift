// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import Foundation
import UIKit

/**
 * The videos being written anew (VideoTranscode.swift), by the id the
 * Rust side gives each: `videoCancel` and `videoProgress` find them here.
 *
 * The background. iOS takes the GPU and the encoder from an app that left
 * the screen long before it freezes it, and the reader or the writer then
 * fails. Such an end is not the file's fault, so it is answered as
 * `interrupted` (the Rust side writes the video again later), never as a
 * failure (which would send the original): any failure that ends while
 * the app is in the background, or in the first seconds after it came
 * back (`VideoRules.settle`); a transcode asked for while the app is in
 * the background is refused at once with `interrupted`. Each transcode
 * also runs inside a task of the app in the background
 * (`beginBackgroundTask`); when its time runs out the transcode is
 * stopped as `interrupted` before the task ends.
 *
 * The files. `dst` (the Rust side's `<name>.mp4.part`) lies under the
 * app's data, which on an iPhone is the App Group's container, shared
 * with the share extension, and iOS kills an app frozen while it holds a
 * lock on a file there. AVAssetWriter holds an exclusive lock on its own
 * file beside the one it writes (`<file>.sb-…`) for as long as it writes
 * (checked on macOS 27, 2026-12-20: every shared or exclusive lock,
 * fcntl or flock, from another process refused with EAGAIN; none on the
 * file itself, none on the source the reader reads). So the video is
 * written in the app's own temporary folder (`VideoTranscoder.folder`)
 * and moved to `dst` only when whole: no file of the group is locked or
 * even open for writing while a transcode runs. Every end, the expiry's
 * included, cancels the reader and the writer and deletes what was
 * written before the task in the background ends.
 *
 * The share extension does not link this plugin, so `UIApplication.shared`
 * is always there.
 */
final class Videos {
  /** How a start went. */
  enum Start {
    case started
    /** One runs under this id. */
    case busy
    /** The app is off the screen: answered `interrupted`, to be asked again later. */
    case background
  }

  private let lock = NSLock()
  private var running: [String: VideoTranscoder] = [:]
  /** The last thousandths of each id, also after its end, for `videoProgress`. */
  private var last: [String: Int] = [:]
  /** Whether the app is off the screen, as the notifications on the main thread said. */
  private var inBackground = false
  /** When the app came back to the screen (`ProcessInfo.systemUptime`); nil when it never left. */
  private var foregroundAt: TimeInterval?
  private var observers: [NSObjectProtocol] = []

  init() {
    // Made with the plugin, before any transcode: what a killed run left goes.
    VideoTranscoder.clearLeftovers()
    let center = NotificationCenter.default
    observers.append(
      center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: nil) {
        [weak self] _ in self?.setBackground(true)
      })
    observers.append(
      center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: nil) {
        [weak self] _ in self?.setBackground(false)
      })
    // The state now, read on the main thread (the plugin may be made elsewhere).
    DispatchQueue.main.async { [weak self] in
      if UIApplication.shared.applicationState == .background { self?.setBackground(true) }
    }
  }

  deinit {
    observers.forEach { NotificationCenter.default.removeObserver($0) }
  }

  private func setBackground(_ background: Bool) {
    lock.lock()
    if inBackground && !background { foregroundAt = ProcessInfo.processInfo.systemUptime }
    inBackground = background
    lock.unlock()
  }

  /**
   * Starts a transcode under `id`. `answer` is called exactly once, on any
   * thread, unless the start is refused (`busy`, `background`).
   */
  func start(
    id: String, src: URL, dst: URL, target: VideoTarget, progress: @escaping (Int) -> Void,
    answer: @escaping (Result<VideoWritten, VideoStop>) -> Void
  ) -> Start {
    let time = BackgroundTime()
    // The job holds its answer before anything (the expiry, `videoCancel`) can stop it.
    let job = VideoTranscoder(
      src: src, dst: dst, target: target,
      onProgress: { [weak self] permille in
        self?.note(id, permille)
        progress(permille)
      },
      done: { [weak self] result in
        let settled = self?.ended(id, result) ?? result
        answer(settled)
        time.end()
      })
    lock.lock()
    if inBackground {
      lock.unlock()
      return .background
    }
    if running[id] != nil {
      lock.unlock()
      return .busy
    }
    running[id] = job
    if last.count > 64 { last = last.filter { running[$0.key] != nil } }
    last[id] = 0
    lock.unlock()

    time.begin { job.cancel(.interrupted) }
    job.start()
    return .started
  }

  /** The user's stop of `id`; nothing when nothing runs under it. */
  func cancel(_ id: String) {
    lock.lock()
    let job = running[id]
    lock.unlock()
    job?.cancel(.cancelled)
  }

  /** The last thousandths reached by `id` (read of the job while it runs); 0 for an id never seen. */
  func progress(_ id: String) -> Int {
    lock.lock()
    let job = running[id]
    let kept = last[id] ?? 0
    lock.unlock()
    return max(kept, job?.permille ?? 0)
  }

  private func note(_ id: String, _ permille: Int) {
    lock.lock()
    last[id] = max(last[id] ?? 0, permille)
    lock.unlock()
  }

  /** The one place a job ends: it is forgotten, and its failure settled by the app's state. */
  private func ended(_ id: String, _ result: Result<VideoWritten, VideoStop>) -> Result<VideoWritten, VideoStop> {
    lock.lock()
    running[id] = nil
    if case .success = result { last[id] = 1000 }
    let background = inBackground
    let since = foregroundAt.map { ProcessInfo.processInfo.systemUptime - $0 }
    lock.unlock()
    guard case .failure(let stop) = result else { return result }
    let settled = VideoRules.settle(stop, inBackground: background, sinceForeground: since)
    if settled != stop { mediaLog("video: \(stop.message) while the app was in the background, answered as interrupted") }
    return .failure(settled)
  }
}

/**
 * A task of the app in the background for one transcode: begun after the
 * job holds its answer, ended once, by the job's end or by iOS when the
 * time runs out (after `expired`, which stops the job before the task
 * ends). An end that comes before the beginning keeps it from beginning.
 */
private final class BackgroundTime: @unchecked Sendable {
  private let lock = NSLock()
  private var task = UIBackgroundTaskIdentifier.invalid
  private var over = false

  func begin(expired: @escaping () -> Void) {
    // Safe on any thread; the handler comes on the main one.
    let id = UIApplication.shared.beginBackgroundTask(withName: "net.veydan.media.video") { [weak self] in
      mediaLog("video: the time in the background ran out, the transcode stops as interrupted")
      expired()
      self?.end()
    }
    lock.lock()
    if over {
      lock.unlock()
      UIApplication.shared.endBackgroundTask(id)
      return
    }
    task = id
    lock.unlock()
  }

  func end() {
    lock.lock()
    over = true
    let id = task
    task = .invalid
    lock.unlock()
    // Safe on any thread; in the handler of the expiry it must end before the handler returns.
    if id != .invalid { UIApplication.shared.endBackgroundTask(id) }
  }
}
