// SPDX-FileCopyrightText: 2026 Veydan Project
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms of the licence (its section 7): NOTICE.md

import AVFoundation
import AudioToolbox
import CoreMedia
import Foundation

/*
 * A picked video read and written anew for the levels of sending (SD,
 * HD), as VideoTranscode.kt does on Android; the Rust side decides
 * whether a file is written anew at all (messenger-media, `video::plan`)
 * and calls `videoProbe`, `videoTranscode`, `videoCancel`.
 *
 * What is written: H.264 (High profile, the level the encoder picks) and
 * AAC-LC in an MP4 with its index first; the picture upright (the turn of
 * the source is rendered into the pixels, so no player has to honour a
 * matrix), its shorter side at most the level's and never larger than the
 * source's, both sides even; at most `maxFps` frames a second, frames
 * dropped with their own timestamps (a variable rate stays variable); SDR
 * 8-bit Rec.709, an HDR source (HLG, PQ, Dolby Vision) tone-mapped by
 * AVFoundation's own compositor; the sound at the source's sample rate,
 * mono as mono, anything wider than stereo as stereo; nothing of the
 * place and the time the video was taken.
 *
 * How a transcode ends, as the Rust side reads the message of a refusal:
 * - `cancelled`: the user stopped it (`videoCancel`); nothing is sent.
 * - `interrupted`: the system stopped it: the app left the screen and
 *   iOS took the decoder, the encoder or the GPU away
 *   (`VideoRules.interrupts`, `VideoRules.settle`), or its time in the
 *   background ran out; the same video is to be written again later.
 * - anything else: it could not be written; the file goes as it is. A
 *   source with sound is never answered without its sound written.
 * Nothing is left at `dst` in any of the three.
 *
 * Foundation and AVFoundation alone, no Tauri and no UIKit, so that the
 * same file runs on a Mac against real files (the encoder is the same
 * VideoToolbox).
 */

/** What a level asks of a video, as the Rust side's `Target` sends it. */
struct VideoTarget {
  let shortSide: Int
  let maxFps: Int
  let videoBps: Int
  let audioBps: Int
}

/** The sound of a video file. */
struct VideoSound {
  /** `aac` or `other`. */
  var codec = "other"
  /** Bits a second; 0 when unknown. */
  var bps = 0
  var channels = 0
  var sampleRate = 0
}

/** What `videoProbe` answers: the Rust side's `VideoInfo`, in its names. */
struct VideoInfo {
  /** `mp4`, `mov`, `other`. */
  var container = "other"
  /** `h264`, `hevc`, `av1`, `vp9`, `vp8`, `other`. */
  var video = "other"
  /** The picture as it is coded, before `rotation`. */
  var width = 0
  var height = 0
  /** 0, 90, 180 or 270: how the player turns the picture. */
  var rotation = 0
  /** Frames a second; 0 when unknown. */
  var fps = 0.0
  /** Bits a second of the picture; 0 when unknown. */
  var videoBps = 0
  /** More than 8 bits a colour, or a transfer other than SDR's. */
  var hdr = false
  var audio: VideoSound?
  var durationMs = 0

  /** The picture as it is shown. */
  var shown: (width: Int, height: Int) {
    return rotation % 180 == 90 ? (height, width) : (width, height)
  }

  var json: [String: Any] {
    var answer: [String: Any] = [
      "container": container, "video": video, "width": width, "height": height,
      "rotation": rotation, "fps": fps, "videoBps": videoBps, "hdr": hdr,
      "durationMs": durationMs,
    ]
    if let a = audio {
      answer["audio"] = ["codec": a.codec, "bps": a.bps, "channels": a.channels, "sampleRate": a.sampleRate]
    } else {
      answer["audio"] = NSNull()
    }
    return answer
  }
}

/** What `videoTranscode` answers: the picture as it is shown, and how long the file is. */
struct VideoWritten {
  let width: Int
  let height: Int
  let durationMs: Int

  var json: [String: Any] {
    return ["width": width, "height": height, "durationMs": durationMs]
  }
}

/** Why a transcode ended without a file; `message` is what the Rust side reads (see the top of the file). */
enum VideoStop: Error, Equatable {
  case cancelled
  case interrupted
  case failed(String)

  var message: String {
    switch self {
    case .cancelled: return "cancelled"
    case .interrupted: return "interrupted"
    case .failed(let why): return why
    }
  }
}

// ─── The rules ─────────────────────────────────────────────────────────────

enum VideoRules {
  /**
   * The picture written for a shown size, as messenger-media's
   * `output_dim`: the shorter side at most `shortSide`, never larger than
   * the source, the same shape, both sides even.
   */
  static func outputDim(width: Int, height: Int, shortSide: Int) -> (width: Int, height: Int) {
    let short = min(width, height)
    if short <= 0 { return (0, 0) }
    let even = { (v: Int) -> Int in (max(v, 2) / 2) * 2 }
    if short <= shortSide { return (even(width), even(height)) }
    // To the nearest even number: 3840 × 2160 at 480 lines is 854 wide.
    let scaled = { (side: Int) -> Int in even(side * shortSide / short + 1) }
    return (scaled(width), scaled(height))
  }

  /** The turn of a track's matrix in whole quarters: 0, 90, 180, 270. */
  static func rotation(_ t: CGAffineTransform) -> Int {
    let degrees = atan2(Double(t.b), Double(t.a)) * 180 / Double.pi
    let quarters = Int((degrees / 90).rounded())
    return ((quarters % 4) + 4) % 4 * 90
  }

  /** The video codec of a track's format: the Rust side's words. */
  static func videoCodec(_ subtype: FourCharCode) -> String {
    switch fourCC(subtype) {
    case "avc1", "avc3": return "h264"
    case "hvc1", "hev1", "dvh1", "dvhe": return "hevc"
    case "av01": return "av1"
    case "vp09": return "vp9"
    case "vp08": return "vp8"
    default: return "other"
    }
  }

  /** Dolby Vision on HEVC or H.264 (an iPhone's HDR): HDR whatever the rest says. */
  static func isDolbyVision(_ subtype: FourCharCode) -> Bool {
    return ["dvh1", "dvhe", "dva1", "dvav"].contains(fourCC(subtype))
  }

  /** AAC of the kinds every player decodes (LC, HE, HE v2); the low-delay ones are `other`. */
  static func audioCodec(_ format: AudioFormatID) -> String {
    switch format {
    case kAudioFormatMPEG4AAC, kAudioFormatMPEG4AAC_HE, kAudioFormatMPEG4AAC_HE_V2: return "aac"
    default: return "other"
    }
  }

  static func fourCC(_ code: FourCharCode) -> String {
    let bytes = [24, 16, 8, 0].map { UInt8((code >> $0) & 0xFF) }
    return String(bytes: bytes, encoding: .isoLatin1) ?? ""
  }

  /**
   * The container by the first box of the file: `mov` for QuickTime's
   * brand (or an old QuickTime file without `ftyp`), `mp4` for the brands
   * of ISO MP4, `other` for anything else.
   */
  static func container(_ head: Data) -> String {
    guard head.count >= 12 else { return "other" }
    let box = String(bytes: head[4..<8], encoding: .isoLatin1) ?? ""
    if box != "ftyp" {
      return ["moov", "mdat", "wide", "free", "skip"].contains(box) ? "mov" : "other"
    }
    let brand = String(bytes: head[8..<12], encoding: .isoLatin1) ?? ""
    if brand == "qt  " { return "mov" }
    let mp4 = ["isom", "iso2", "iso3", "iso4", "iso5", "iso6", "mp41", "mp42", "avc1", "M4V ", "M4VP", "MSNV", "mmp4"]
    return mp4.contains(brand) ? "mp4" : "other"
  }

  /** Done of a whole, in thousandths, 0…1000. */
  static func permille(_ done: Double, of total: Double) -> Int {
    guard total.isFinite, total > 0, done.isFinite else { return 0 }
    return max(0, min(1000, Int(done / total * 1000)))
  }
}

extension VideoRules {
  /**
   * The rate written for a source of `fps` at `maxFps` at the most: every
   * n-th frame, so that the frames stay evenly spaced (50 becomes 25, not
   * 30 of uneven gaps). A tenth of tolerance keeps a camera's 30.5 whole.
   * `maxFps` when the source's rate is unknown.
   */
  static func keptFps(_ fps: Double, maxFps: Int) -> Double {
    guard fps > 0, maxFps > 0 else { return Double(maxFps) }
    let every = max(1, (fps / Double(maxFps) - 0.1).rounded(.up))
    return fps / every
  }
}

extension VideoRules {
  /** The bounds past which a measured number is taken as unknown: a day, a gigabit, 1000 frames, 16384 pixels. */
  static let maxMs = 86_400_000.0
  static let maxBps = 1_000_000_000.0
  static let maxFps = 1000.0
  static let maxSide = 16384.0
  static let maxSampleRate = 768_000.0
  static let maxChannels = 64.0

  /**
   * A number read of a file as a whole one: 0 (unknown) for NaN, an
   * infinity, a negative or anything above `limit`. Every conversion of a
   * read number goes through here or `real`: a damaged or hostile file
   * gives NaN and infinities, and `Int(_:)` traps on them.
   */
  static func whole(_ x: Double, limit: Double) -> Int {
    guard x.isFinite, x >= 0, x <= limit else { return 0 }
    return Int(x.rounded())
  }

  /** The same for a number kept as a real one (the frame rate). */
  static func real(_ x: Double, limit: Double) -> Double {
    guard x.isFinite, x >= 0, x <= limit else { return 0 }
    return x
  }

  /** A time in milliseconds; 0 for a time that is not a number (indefinite, infinite, invalid). */
  static func ms(_ t: CMTime) -> Int {
    return t.isNumeric ? whole(t.seconds * 1000, limit: maxMs) : 0
  }

  /**
   * The errors of AVFoundation and VideoToolbox that mean «the system took
   * the decoder, the encoder or the GPU away», not «this file cannot be
   * written»: what an app that left the screen gets. The video is to be
   * written again later, so they end a transcode as `interrupted`.
   */
  static let interruptingAVErrors: Set<Int> = [
    -11847,  // AVErrorOperationInterrupted
    -11818,  // AVErrorSessionWasInterrupted
    -11819,  // AVErrorMediaServicesWereReset
    -11839,  // AVErrorDecoderTemporarilyUnavailable
    -11840,  // AVErrorEncoderTemporarilyUnavailable
  ]
  static let interruptingOSStatus: Set<Int> = [
    -12903,  // kVTInvalidSessionErr: the session was torn down
    -12913,  // kVTVideoDecoderNotAvailableNowErr
    -12915,  // kVTVideoEncoderNotAvailableNowErr
  ]

  /** Whether `error`, or an error under it, is one of the above. */
  static func interrupts(_ error: Error?) -> Bool {
    var next = error.map { $0 as NSError }
    var depth = 0
    while let e = next, depth < 8 {
      if e.domain == AVFoundationErrorDomain && interruptingAVErrors.contains(e.code) { return true }
      if e.domain == NSOSStatusErrorDomain && interruptingOSStatus.contains(e.code) { return true }
      next = e.userInfo[NSUnderlyingErrorKey] as? NSError
      depth += 1
    }
    return false
  }

  /** How an error of the reader or the writer ends a transcode. */
  static func stop(for error: Error?, _ what: String) -> VideoStop {
    if interrupts(error) { return .interrupted }
    guard let error = error else { return .failed(what) }
    let ns = error as NSError
    return .failed("\(what): \(ns.domain) \(ns.code)")
  }

  /** A failure this soon after the app came back to the screen is still the background's. */
  static let backgroundGrace = 3.0

  /**
   * The answer of a transcode as the app's state makes it: a failure while
   * the app is off the screen, or within `backgroundGrace` seconds of its
   * return, is `interrupted` (iOS takes the GPU and the encoder from an app
   * in the background long before its time there runs out, with errors
   * that are not always the ones above); `cancelled` and `interrupted`
   * stay as they are. `sinceForeground` is nil when the app never left
   * the screen.
   */
  static func settle(_ stop: VideoStop, inBackground: Bool, sinceForeground: Double?) -> VideoStop {
    guard case .failed = stop else { return stop }
    if inBackground { return .interrupted }
    if let since = sinceForeground, since >= 0, since < backgroundGrace { return .interrupted }
    return stop
  }
}

/**
 * Which frames stay at `fps` at the most (`VideoRules.keptFps`): a frame
 * stays when it comes no earlier than its turn, less a fifth of a frame
 * for the jitter of a camera's timestamps; its turn moves one frame on,
 * or from the frame itself when the source is slower. 60 and 120 become
 * 30, 50 becomes 25, 24, 25 and 30 stay whole, a variable rate keeps its
 * own timestamps.
 */
struct FrameGate {
  let gap: Double
  private var due = -Double.infinity

  init(fps: Double) {
    gap = fps > 0 ? 1 / fps : 0
  }

  mutating func keep(_ t: Double) -> Bool {
    if gap == 0 { return true }
    if t < due - gap / 5 { return false }
    due = t >= due + gap ? t + gap : due + gap
    return true
  }
}

// ─── The probe ─────────────────────────────────────────────────────────────

/** The tracks of a file and what was read of them; the transcode reuses them. */
struct VideoSource {
  let asset: AVURLAsset
  let video: AVAssetTrack
  let audio: AVAssetTrack?
  let transform: CGAffineTransform
  let natural: CGSize
  let duration: CMTime
  let info: VideoInfo
}

enum VideoProbe {
  /** `videoProbe`: what a player and the rules need of the file at `url`. */
  static func info(_ url: URL) async throws -> VideoInfo {
    return try await source(url).info
  }

  static func source(_ url: URL) async throws -> VideoSource {
    guard FileManager.default.isReadableFile(atPath: url.path) else { throw VideoStop.failed("no such file") }
    do {
      return try await read(url)
    } catch let stop as VideoStop {
      throw stop
    } catch {
      if VideoRules.interrupts(error) { throw VideoStop.interrupted }
      let ns = error as NSError
      throw VideoStop.failed("not a video AVFoundation reads: \(ns.domain) \(ns.code)")
    }
  }

  private static func read(_ url: URL) async throws -> VideoSource {
    let asset = AVURLAsset(url: url, options: [AVURLAssetPreferPreciseDurationAndTimingKey: true])
    // One property a call: a load of several is generic over a pack, which
    // needs the runtime of iOS 17.
    guard let video = try await asset.loadTracks(withMediaType: .video).first else {
      throw VideoStop.failed("no video track")
    }
    let audio = try await asset.loadTracks(withMediaType: .audio).first
    // `isNumeric`, not `isValid`: an indefinite time is valid and its seconds are NaN.
    var duration = try await asset.load(.duration)
    if VideoRules.ms(duration) == 0 { duration = try await video.load(.timeRange).end }

    var info = VideoInfo()
    info.container = VideoRules.container(head(url))
    let natural = try await video.load(.naturalSize)
    let transform = try await video.load(.preferredTransform)
    info.rotation = VideoRules.rotation(transform)
    let formats = try await video.load(.formatDescriptions)
    if let format = formats.first {
      let subtype = CMFormatDescriptionGetMediaSubType(format)
      info.video = VideoRules.videoCodec(subtype)
      let coded = CMVideoFormatDescriptionGetDimensions(format)
      let w = VideoRules.whole(Double(natural.width), limit: VideoRules.maxSide)
      let h = VideoRules.whole(Double(natural.height), limit: VideoRules.maxSide)
      info.width = w > 0 ? w : VideoRules.whole(Double(coded.width), limit: VideoRules.maxSide)
      info.height = h > 0 ? h : VideoRules.whole(Double(coded.height), limit: VideoRules.maxSide)
      info.hdr = VideoRules.isDolbyVision(subtype) || isHdr(format)
    }
    let characteristics = try await video.load(.mediaCharacteristics)
    if characteristics.contains(.containsHDRVideo) { info.hdr = true }
    let nominal = VideoRules.real(Double(try await video.load(.nominalFrameRate)), limit: VideoRules.maxFps)
    if nominal > 0 {
      info.fps = (nominal * 1000).rounded() / 1000
    } else {
      let shortest = try await video.load(.minFrameDuration)
      if shortest.isNumeric && shortest.seconds > 0 {
        info.fps = VideoRules.real(1 / shortest.seconds, limit: VideoRules.maxFps)
      }
    }
    info.videoBps = VideoRules.whole(Double(try await video.load(.estimatedDataRate)), limit: VideoRules.maxBps)
    info.durationMs = VideoRules.ms(duration)

    if let audio = audio {
      var sound = VideoSound()
      if let format = try await audio.load(.formatDescriptions).first,
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(format)?.pointee
      {
        sound.codec = VideoRules.audioCodec(asbd.mFormatID)
        sound.channels = VideoRules.whole(Double(asbd.mChannelsPerFrame), limit: VideoRules.maxChannels)
        sound.sampleRate = VideoRules.whole(asbd.mSampleRate, limit: VideoRules.maxSampleRate)
      }
      sound.bps = VideoRules.whole(Double(try await audio.load(.estimatedDataRate)), limit: VideoRules.maxBps)
      info.audio = sound
    }
    return VideoSource(
      asset: asset, video: video, audio: audio, transform: transform, natural: natural,
      duration: duration, info: info)
  }

  /** HLG or PQ, or more than 8 bits a colour, as the format says. */
  private static func isHdr(_ format: CMFormatDescription) -> Bool {
    if let transfer = CMFormatDescriptionGetExtension(format, extensionKey: kCMFormatDescriptionExtension_TransferFunction)
      as? String,
      transfer == (kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG as String)
        || transfer == (kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ as String)
    {
      return true
    }
    if let bits = CMFormatDescriptionGetExtension(format, extensionKey: kCMFormatDescriptionExtension_BitsPerComponent)
      as? NSNumber, bits.intValue > 8
    {
      return true
    }
    return false
  }

  private static func head(_ url: URL) -> Data {
    guard let file = try? FileHandle(forReadingFrom: url) else { return Data() }
    defer { try? file.close() }
    return file.readData(ofLength: 12)
  }
}

// ─── The sound's settings ──────────────────────────────────────────────────

enum AacSettings {
  /**
   * The sample rate and the bitrate the AAC encoder takes for `rate` and
   * `channels`: the source's rate when the encoder takes it, else the
   * nearest it takes; the largest bitrate it takes up to `bps`, or its
   * smallest when every one is above. Asked of the encoder itself, since
   * a rate or a bitrate it refuses fails the whole writer.
   */
  static func choose(rate: Int, channels: Int, bps: Int) -> (rate: Int, bps: Int) {
    let source = rate > 0 ? rate : 44100
    // What the encoder takes depends on what comes in: never above the source's rate.
    let rates = applicable(kAudioConverterApplicableEncodeSampleRates, pcm: source, aac: 44100, channels: channels)
    var chosenRate = source
    if !rates.isEmpty && !rates.contains(chosenRate) {
      chosenRate = rates.min(by: { abs($0 - source) < abs($1 - source) }) ?? 44100
    }
    let bitrates = applicable(kAudioConverterApplicableEncodeBitRates, pcm: chosenRate, aac: chosenRate, channels: channels)
    guard !bitrates.isEmpty else { return (chosenRate, bps) }
    let chosenBps = bitrates.filter { $0 <= bps }.max() ?? bitrates.min() ?? bps
    return (chosenRate, chosenBps)
  }

  /** A property of an AAC encoder from PCM of `pcm` Hz to `aac` Hz: a list of ranges, their ends. */
  private static func applicable(_ property: AudioConverterPropertyID, pcm rate: Int, aac aacRate: Int, channels: Int)
    -> [Int]
  {
    var pcm = AudioStreamBasicDescription(
      mSampleRate: Float64(rate), mFormatID: kAudioFormatLinearPCM,
      mFormatFlags: kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked,
      mBytesPerPacket: UInt32(2 * channels), mFramesPerPacket: 1, mBytesPerFrame: UInt32(2 * channels),
      mChannelsPerFrame: UInt32(channels), mBitsPerChannel: 16, mReserved: 0)
    var aac = AudioStreamBasicDescription(
      mSampleRate: Float64(aacRate), mFormatID: kAudioFormatMPEG4AAC, mFormatFlags: 0, mBytesPerPacket: 0,
      mFramesPerPacket: 1024, mBytesPerFrame: 0, mChannelsPerFrame: UInt32(channels), mBitsPerChannel: 0,
      mReserved: 0)
    var converter: AudioConverterRef?
    guard AudioConverterNew(&pcm, &aac, &converter) == noErr, let c = converter else { return [] }
    defer { AudioConverterDispose(c) }
    var size: UInt32 = 0
    guard AudioConverterGetPropertyInfo(c, property, &size, nil) == noErr, size > 0 else { return [] }
    let count = Int(size) / MemoryLayout<AudioValueRange>.size
    var ranges = [AudioValueRange](repeating: AudioValueRange(), count: count)
    guard AudioConverterGetProperty(c, property, &size, &ranges) == noErr else { return [] }
    return Array(Set(ranges.flatMap { [Int($0.mMinimum), Int($0.mMaximum)] }.filter { $0 > 0 })).sorted()
  }
}

// ─── The transcode ─────────────────────────────────────────────────────────

/** A flag that is taken once: an input leaves the group once. */
private final class Once: @unchecked Sendable {
  private let lock = NSLock()
  private var taken = false

  func take() -> Bool {
    lock.lock()
    defer { lock.unlock() }
    if taken { return false }
    taken = true
    return true
  }
}

/**
 * The calls on the reader and the writer that must never run at once: a
 * `cancelReading` from another thread while `copyNextSampleBuffer` renders
 * a frame of the video composition, or while `startReading` sets the
 * outputs up, crashes inside MediaToolbox (both seen on macOS 27 when a
 * cancel came at random moments, 2026-12-20). The reads share the lock;
 * the start, the finish and the cancel take it alone, so a cancel waits
 * for the frame in flight, and nothing starts or finishes after it.
 */
private final class Gate: @unchecked Sendable {
  private let lock: UnsafeMutablePointer<pthread_rwlock_t>
  private var cancelled = false
  private var started = false
  private var finishing = false

  init() {
    lock = .allocate(capacity: 1)
    pthread_rwlock_init(lock, nil)
  }

  deinit {
    pthread_rwlock_destroy(lock)
    lock.deallocate()
  }

  /** Starts the reader and the writer; false when a cancel came first (nothing is written then). */
  func start(_ reader: AVAssetReader, _ writer: AVAssetWriter) throws -> Bool {
    pthread_rwlock_wrlock(lock)
    defer { pthread_rwlock_unlock(lock) }
    if cancelled { return false }
    guard reader.startReading() else { throw VideoRules.stop(for: reader.error, "the video is not read") }
    started = true
    guard writer.startWriting() else { throw VideoRules.stop(for: writer.error, "the video is not written") }
    writer.startSession(atSourceTime: .zero)
    return true
  }

  /** The next sample of `output`; nil at its end, or after the cancel. */
  func next(_ output: AVAssetReaderOutput) -> CMSampleBuffer? {
    pthread_rwlock_rdlock(lock)
    defer { pthread_rwlock_unlock(lock) }
    if cancelled { return nil }
    return output.copyNextSampleBuffer()
  }

  /** Closes the file; false when a cancel came first. */
  func finish(_ writer: AVAssetWriter, _ then: @escaping () -> Void) -> Bool {
    pthread_rwlock_wrlock(lock)
    defer { pthread_rwlock_unlock(lock) }
    if cancelled { return false }
    finishing = true
    writer.finishWriting(completionHandler: then)
    return true
  }

  /**
   * Cancels what was started. A writer already closing its file is left
   * to it: its handler sees the end and deletes the file.
   */
  func cancel(_ reader: AVAssetReader, _ writer: AVAssetWriter) {
    pthread_rwlock_wrlock(lock)
    defer { pthread_rwlock_unlock(lock) }
    if cancelled { return }
    cancelled = true
    guard started else { return }
    reader.cancelReading()
    if !finishing && writer.status == .writing { writer.cancelWriting() }
  }
}

/**
 * One video written anew. `done` is given at the start, so that whatever
 * ends it (its own end, `cancel` from any thread, before or after `start`)
 * answers through it, exactly once. The reader and the writer are pulled on
 * two serial queues of their own (`requestMediaDataWhenReady`); the group
 * of the two is only for the normal end, when both inputs ran out: a
 * failed append, a failed reader, or a writer found failed by the watchdog
 * ends the transcode at once, since an input that waits for a writer that
 * failed may never be called again. What changes after the start is
 * behind `lock`.
 */
final class VideoTranscoder: @unchecked Sendable {
  let src: URL
  let dst: URL
  /**
   * Where the file is written: the app's own temporary folder, moved to
   * `dst` only when whole. On an iPhone `dst` lies in the App Group's
   * container (the app's data), and AVAssetWriter holds an exclusive lock
   * on its own file beside the one it writes (`<file>.sb-…`) for as long
   * as it writes (seen on macOS 27: every lock from another process
   * refused, 2026-12-20); iOS kills an app frozen while it holds a lock
   * on a file of a shared container. A name ending in `.mp4` also lets
   * AVFoundation open the file again (it refuses `….mp4.part`).
   */
  let work: URL
  let target: VideoTarget
  /** Thousandths done, at most twice a second, and 1000 once at the end. */
  private let onProgress: (Int) -> Void
  private let done: (Result<VideoWritten, VideoStop>) -> Void

  private let lock = NSLock()
  private var stop: VideoStop?
  private var ended = false
  private var ownsDst = false
  private var reader: AVAssetReader?
  private var gate: Gate?
  private var writer: AVAssetWriter?
  private var watchdog: DispatchSourceTimer?
  private var lastPermille = 0
  private var lastSent: UInt64 = 0

  init(
    src: URL, dst: URL, target: VideoTarget, onProgress: @escaping (Int) -> Void,
    done: @escaping (Result<VideoWritten, VideoStop>) -> Void
  ) {
    self.src = src
    self.dst = dst
    self.work = Self.folder.appendingPathComponent(UUID().uuidString + ".mp4")
    self.target = target
    self.onProgress = onProgress
    self.done = done
  }

  /** The folder of the files being written, in the app's own temporary folder. */
  static let folder = FileManager.default.temporaryDirectory.appendingPathComponent("veydan-video", isDirectory: true)

  /** What a run of the app before left (it was killed mid-write): only when nothing is being written. */
  static func clearLeftovers() {
    try? FileManager.default.removeItem(at: folder)
  }

  /** The last thousandths reached (for `videoProgress`). */
  var permille: Int {
    lock.lock()
    defer { lock.unlock() }
    return lastPermille
  }

  /** Starts it, unless it was cancelled already (and so answered). */
  func start() {
    if isOver { return }
    Task.detached(priority: .userInitiated) {
      do {
        try await self.run()
      } catch let stop as VideoStop {
        self.end(.failure(stop))
      } catch {
        self.end(.failure(VideoRules.stop(for: error, "the video is not written")))
      }
    }
  }

  /**
   * Stops it (`.cancelled` or `.interrupted`): the reader and the writer
   * are cancelled here, before this returns, the file and the writer's
   * own file deleted, and `done` called.
   */
  func cancel(_ why: VideoStop) {
    lock.lock()
    if ended || stop != nil {
      lock.unlock()
      return
    }
    stop = why
    lock.unlock()
    end(.failure(why))
  }

  /** Cancelled, or ended in any way. */
  private var isOver: Bool {
    lock.lock()
    defer { lock.unlock() }
    return ended || stop != nil
  }

  private func run() async throws {
    if FileManager.default.fileExists(atPath: dst.path) { throw VideoStop.failed("dst exists") }
    let source = try await VideoProbe.source(src)
    guard VideoRules.ms(source.duration) > 0 else { throw VideoStop.failed("a video without a length") }
    let natural = (
      VideoRules.whole(Double(source.natural.width), limit: VideoRules.maxSide),
      VideoRules.whole(Double(source.natural.height), limit: VideoRules.maxSide)
    )
    let shown = source.info.shown
    let out = VideoRules.outputDim(width: shown.width, height: shown.height, shortSide: target.shortSide)
    guard natural.0 > 0, natural.1 > 0, out.width > 0, out.height > 0 else {
      throw VideoStop.failed("a video without a size")
    }
    let fps = VideoRules.keptFps(source.info.fps, maxFps: target.maxFps)
    let wholeFps = max(1, VideoRules.whole(fps, limit: VideoRules.maxFps))

    let reader = try AVAssetReader(asset: source.asset)
    let videoOut = AVAssetReaderVideoCompositionOutput(
      videoTracks: [source.video],
      videoSettings: [
        kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any](),
      ])
    videoOut.videoComposition = composition(source, width: out.width, height: out.height)
    videoOut.alwaysCopiesSampleData = false

    try FileManager.default.createDirectory(at: Self.folder, withIntermediateDirectories: true)
    let writer = try AVAssetWriter(outputURL: work, fileType: .mp4)
    writer.shouldOptimizeForNetworkUse = true
    writer.metadata = []
    let videoIn = AVAssetWriterInput(
      mediaType: .video,
      outputSettings: [
        AVVideoCodecKey: AVVideoCodecType.h264,
        AVVideoWidthKey: out.width,
        AVVideoHeightKey: out.height,
        AVVideoColorPropertiesKey: [
          AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2,
          AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2,
          AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2,
        ],
        AVVideoCompressionPropertiesKey: [
          AVVideoAverageBitRateKey: target.videoBps,
          AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
          AVVideoH264EntropyModeKey: AVVideoH264EntropyModeCABAC,
          AVVideoExpectedSourceFrameRateKey: wholeFps,
          AVVideoMaxKeyFrameIntervalKey: wholeFps * 2,
          AVVideoMaxKeyFrameIntervalDurationKey: 2,
          AVVideoAllowFrameReorderingKey: true,
        ],
      ])
    videoIn.expectsMediaDataInRealTime = false
    guard reader.canAdd(videoOut), writer.canAdd(videoIn) else { throw VideoStop.failed("the video is not written") }

    // The sound is decided before anything is added: a source with sound
    // either has it written or is not written at all (the file then goes
    // as it is). An output added and never read would stall the reader.
    var sound: (out: AVAssetReaderAudioMixOutput, into: AVAssetWriterInput)?
    if let track = source.audio {
      guard let a = source.info.audio, a.channels > 0 else { throw VideoStop.failed("the sound is not read") }
      let channels = a.channels == 1 ? 1 : 2
      let chosen = AacSettings.choose(rate: a.sampleRate, channels: channels, bps: target.audioBps)
      let output = AVAssetReaderAudioMixOutput(
        audioTracks: [track],
        audioSettings: [
          AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMBitDepthKey: 16, AVLinearPCMIsFloatKey: false,
          AVLinearPCMIsBigEndianKey: false, AVLinearPCMIsNonInterleaved: false,
          AVSampleRateKey: chosen.rate, AVNumberOfChannelsKey: channels,
          AVChannelLayoutKey: layout(channels),
        ])
      output.alwaysCopiesSampleData = false
      let input = AVAssetWriterInput(
        mediaType: .audio,
        outputSettings: [
          AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: chosen.rate, AVNumberOfChannelsKey: channels,
          AVEncoderBitRateKey: chosen.bps, AVChannelLayoutKey: layout(channels),
        ])
      input.expectsMediaDataInRealTime = false
      guard reader.canAdd(output), writer.canAdd(input) else { throw VideoStop.failed("the sound is not written") }
      sound = (output, input)
    }
    reader.add(videoOut)
    writer.add(videoIn)
    if let s = sound {
      reader.add(s.out)
      writer.add(s.into)
    }

    let calls = Gate()
    if !adopt(reader, calls, writer) { return }
    // False: cancelled before the start, and so answered; nothing was written.
    guard try calls.start(reader, writer) else { return }
    watch(reader, writer)

    let total = source.duration.seconds
    let group = DispatchGroup()
    group.enter()
    var gate = FrameGate(fps: fps)
    let videoLeft = Once()
    // The pull blocks hold the reader, the writer and their ends weakly: an
    // input keeps its block for good, and a writer held by its own input's
    // block is never freed, nor the file it keeps open (one open file and
    // its disk space a cancel, seen on macOS 27, 2026-12-20).
    videoIn.requestMediaDataWhenReady(on: DispatchQueue(label: "net.veydan.media.video.picture")) {
      [weak self, weak reader, weak writer, weak videoIn, weak videoOut] in
      guard let self = self, let reader = reader, let writer = writer, let videoIn = videoIn, let videoOut = videoOut
      else { return }
      while videoIn.isReadyForMoreMediaData {
        if self.isOver { return }
        guard let sample = calls.next(videoOut) else {
          self.ranOut(reader, videoIn, group, videoLeft)
          return
        }
        let at = CMSampleBufferGetPresentationTimeStamp(sample).seconds
        if !gate.keep(at) { continue }
        if !videoIn.append(sample) {
          self.appendFailed(reader, writer)
          return
        }
        self.progressed(VideoRules.permille(at, of: total))
      }
    }
    if let s = sound {
      group.enter()
      let audioLeft = Once()
      let audioIn = s.into
      let audioOut = s.out
      audioIn.requestMediaDataWhenReady(on: DispatchQueue(label: "net.veydan.media.video.sound")) {
        [weak self, weak reader, weak writer, weak audioIn, weak audioOut] in
        guard let self = self, let reader = reader, let writer = writer, let audioIn = audioIn, let audioOut = audioOut
        else { return }
        while audioIn.isReadyForMoreMediaData {
          if self.isOver { return }
          guard let sample = calls.next(audioOut) else {
            self.ranOut(reader, audioIn, group, audioLeft)
            return
          }
          if !audioIn.append(sample) {
            self.appendFailed(reader, writer)
            return
          }
        }
      }
    }
    let hadSound = sound != nil
    // Weak too: the group, held by the blocks, keeps this block until both inputs ran out.
    group.notify(queue: DispatchQueue.global(qos: .userInitiated)) { [weak self, weak reader, weak writer] in
      guard let self = self, let reader = reader, let writer = writer else { return }
      self.finishWriting(reader, writer, calls, shown: out, hadSound: hadSound)
    }
  }

  /** From here the file is this transcode's: an end deletes it. False when it was stopped already. */
  private func adopt(_ reader: AVAssetReader, _ gate: Gate, _ writer: AVAssetWriter) -> Bool {
    lock.lock()
    defer { lock.unlock() }
    if ended || stop != nil { return false }
    self.reader = reader
    self.gate = gate
    self.writer = writer
    ownsDst = true
    return true
  }

  /**
   * An output gave no more samples: the end of its track (the reader is
   * still reading while another output has samples), a failed reader, or
   * a cancel (whose end has answered).
   */
  private func ranOut(_ reader: AVAssetReader, _ input: AVAssetWriterInput, _ group: DispatchGroup, _ left: Once) {
    switch reader.status {
    case .failed:
      end(.failure(VideoRules.stop(for: reader.error, "the video is not read")))
    case .cancelled:
      break
    default:
      if isOver { return }
      input.markAsFinished()
      if left.take() { group.leave() }
    }
  }

  /** An append refused: the writer (or the reader behind it) failed, or a cancel came first. */
  private func appendFailed(_ reader: AVAssetReader, _ writer: AVAssetWriter) {
    if isOver { return }
    if writer.status == .failed {
      end(.failure(VideoRules.stop(for: writer.error, "the video is not written")))
    } else if reader.status == .failed {
      end(.failure(VideoRules.stop(for: reader.error, "the video is not read")))
    } else {
      end(.failure(VideoRules.stop(for: writer.error, "the video is not written")))
    }
  }

  /**
   * Twice a second, whether the reader or the writer failed while no input
   * was being pulled: AVFoundation does not promise to call an input that
   * waits again after its writer failed.
   */
  private func watch(_ reader: AVAssetReader, _ writer: AVAssetWriter) {
    let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.global(qos: .utility))
    timer.schedule(deadline: .now() + 0.5, repeating: 0.5)
    timer.setEventHandler { [weak self] in
      guard let self = self else { return }
      if reader.status == .failed {
        self.end(.failure(VideoRules.stop(for: reader.error, "the video is not read")))
      } else if writer.status == .failed {
        self.end(.failure(VideoRules.stop(for: writer.error, "the video is not written")))
      }
    }
    lock.lock()
    let over = ended
    if !over { watchdog = timer }
    lock.unlock()
    // Always resumed: a timer released before its first resume traps in libdispatch.
    timer.resume()
    if over { timer.cancel() }
  }

  private func finishWriting(
    _ reader: AVAssetReader, _ writer: AVAssetWriter, _ calls: Gate, shown: (width: Int, height: Int),
    hadSound: Bool
  ) {
    if isOver { return }
    if reader.status == .failed {
      end(.failure(VideoRules.stop(for: reader.error, "the video is not read")))
      return
    }
    if writer.status == .failed {
      end(.failure(VideoRules.stop(for: writer.error, "the video is not written")))
      return
    }
    // False when a cancel came first: its end answered, and nothing is closed.
    _ = calls.finish(writer) {
      if self.isOver {
        // Ended while the file was being closed: what the writer finished goes too.
        self.deleteFiles(dst: false)
        return
      }
      guard writer.status == .completed else {
        self.end(.failure(VideoRules.stop(for: writer.error, "the video is not written")))
        return
      }
      Task.detached {
        let written = AVURLAsset(url: self.work)
        let duration = (try? await written.load(.duration)) ?? .invalid
        if hadSound, !(await Self.hasAac(written)) {
          self.end(.failure(.failed("the sound is not written")))
          return
        }
        do {
          try FileManager.default.moveItem(at: self.work, to: self.dst)
        } catch {
          self.end(.failure(.failed("the video is not moved: \((error as NSError).domain) \((error as NSError).code)")))
          return
        }
        // A cancel that came while the file was moved: its end may have missed `dst`.
        if self.isOver {
          try? FileManager.default.removeItem(at: self.dst)
          return
        }
        self.end(.success(VideoWritten(width: shown.width, height: shown.height, durationMs: VideoRules.ms(duration))))
      }
    }
  }

  /** Whether the file written has an AAC track: a source with sound never ends without it. */
  private static func hasAac(_ asset: AVURLAsset) async -> Bool {
    guard let track = (try? await asset.loadTracks(withMediaType: .audio))?.first,
      let format = (try? await track.load(.formatDescriptions))?.first,
      let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(format)?.pointee
    else { return false }
    return asbd.mFormatID == kAudioFormatMPEG4AAC
  }

  /** The progress of the picture: kept below 1000 until the file is whole. */
  private func progressed(_ permille: Int) {
    let now = DispatchTime.now().uptimeNanoseconds
    let value = min(permille, 999)
    lock.lock()
    let send = value > lastPermille && now - lastSent >= 500_000_000
    lastPermille = max(lastPermille, value)
    if send { lastSent = now }
    lock.unlock()
    if send { onProgress(value) }
  }

  /**
   * The one end of every path: a failure cancels the reader and the
   * writer and deletes the file and the writer's own; `done` is called
   * exactly once.
   */
  private func end(_ result: Result<VideoWritten, VideoStop>) {
    lock.lock()
    if ended {
      lock.unlock()
      return
    }
    ended = true
    let reader = self.reader
    let gate = self.gate
    let writer = self.writer
    let owns = ownsDst
    let timer = watchdog
    self.reader = nil
    self.gate = nil
    self.writer = nil
    watchdog = nil
    if case .success = result { lastPermille = 1000 }
    lock.unlock()
    timer?.cancel()
    switch result {
    case .success:
      if owns { deleteFiles(dst: false) }
      onProgress(1000)
    case .failure:
      if let reader = reader, let writer = writer { gate?.cancel(reader, writer) }
      if owns { deleteFiles(dst: true) }
    }
    done(result)
  }

  /**
   * The file being written and the writer's own beside it (`<work>.sb-…`:
   * with the index first it writes there and copies into `work` at the
   * end; it deletes it a moment after a success, never after a cancel,
   * seen on macOS 27, 2026-12-20), and `dst` after a failure (it is this
   * transcode's: it was not there at the start).
   */
  private func deleteFiles(dst alsoDst: Bool) {
    let manager = FileManager.default
    try? manager.removeItem(at: work)
    let prefix = work.lastPathComponent + ".sb-"
    for name in (try? manager.contentsOfDirectory(atPath: Self.folder.path)) ?? [] where name.hasPrefix(prefix) {
      try? manager.removeItem(at: Self.folder.appendingPathComponent(name))
    }
    if alsoDst { try? manager.removeItem(at: dst) }
  }

  /**
   * The picture upright at `width` × `height`: the track's turn and the
   * scale in one matrix, the frames timed as the source's, the colour
   * Rec.709 (from HDR, AVFoundation's compositor tone-maps).
   */
  private func composition(_ source: VideoSource, width: Int, height: Int) -> AVVideoComposition {
    let turned = CGRect(origin: .zero, size: source.natural).applying(source.transform)
    let matrix = source.transform
      .concatenating(CGAffineTransform(translationX: -turned.minX, y: -turned.minY))
      .concatenating(CGAffineTransform(scaleX: CGFloat(width) / turned.width, y: CGFloat(height) / turned.height))
    let layer = AVMutableVideoCompositionLayerInstruction(assetTrack: source.video)
    layer.setTransform(matrix, at: .zero)
    let instruction = AVMutableVideoCompositionInstruction()
    instruction.timeRange = CMTimeRange(start: .zero, duration: source.duration)
    instruction.layerInstructions = [layer]
    let composition = AVMutableVideoComposition()
    composition.renderSize = CGSize(width: width, height: height)
    composition.frameDuration = CMTime(value: 1, timescale: CMTimeScale(min(max(target.maxFps, 1), 1000)))
    composition.sourceTrackIDForFrameTiming = source.video.trackID
    composition.instructions = [instruction]
    composition.colorPrimaries = AVVideoColorPrimaries_ITU_R_709_2
    composition.colorTransferFunction = AVVideoTransferFunction_ITU_R_709_2
    composition.colorYCbCrMatrix = AVVideoYCbCrMatrix_ITU_R_709_2
    return composition
  }

  private func layout(_ channels: Int) -> Data {
    var layout = AudioChannelLayout()
    layout.mChannelLayoutTag = channels == 1 ? kAudioChannelLayoutTag_Mono : kAudioChannelLayoutTag_Stereo
    return Data(bytes: &layout, count: MemoryLayout<AudioChannelLayout>.size)
  }
}
