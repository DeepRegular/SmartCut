//! Where a source's access-point index comes from.
//!
//! Walking every packet is exact but reads the whole file -- around a second
//! per gigabyte from cache, far worse from a disc. Some containers already
//! know where their entry points are: MP4 keeps a sync-sample table, and a
//! Blu-ray carries an EP map in CLIPINF. This is the seam that lets such an
//! index be dropped in instead of the walk.
//!
//! An external index only knows *where* the entry points are. It cannot say
//! whether a GOP is open, or whether the leading pictures hanging off it are
//! safe to discard -- that needs the bitstream. So a source that cannot
//! answer says so, and [`refine_leading`] fills the gaps by inspecting only
//! the handful of access points a cut actually uses.

use anyhow::{anyhow, bail, Result};
use ffmpeg_next as ff;
use crate::input::ReadPackets;

use crate::{bitstream, AccessPoint, Source, VideoInfo};

pub struct Index {
    pub points: Vec<AccessPoint>,
    /// Whether the leading-picture fields were measured or merely assumed.
    pub leading_known: bool,
    /// Whether the stream uses 2:3 pulldown, when the source could tell.
    pub pulldown: Option<bool>,
    /// Whether the pictures come at a rate the frame arithmetic can
    /// predict, when the source could tell. See [`varies`].
    pub variable: Option<bool>,
    /// The shortest time between two pictures shown one after the other, in
    /// seconds, when the source read every picture. See
    /// [`crate::VideoInfo::closest`].
    pub closest: Option<f64>,
    /// Bits per second the pictures take, when the source read them --
    /// all of them, in the walk's case, or enough of them to divide one
    /// into the other, in the disc index's. See [`crate::VideoInfo::bit_rate`],
    /// which is where it ends up.
    pub bit_rate: Option<f64>,
    /// Where the last picture is, in rebased seconds, when the source read
    /// far enough to know -- or where the sound ends, where that is later
    /// and the container says no length at all (see [`walk`]).
    ///
    /// A container usually says how long it is and is usually right. A
    /// program stream is the exception: nothing in it records the length, so
    /// libavformat works one out from the timestamps at either end of the
    /// file, and on a DVD -- four gigabytes written in one run with the
    /// timestamps counting straight through -- it has been seen to come back
    /// with eight seconds for an hour. A pass that read every packet has the
    /// better answer and this is where it says so.
    pub end: Option<f64>,
    /// Whether what this was made from was read to its end. Always so for
    /// the tables, which are read whole or not at all; not so for a walk
    /// whose reading stopped at errors the recording kept giving -- a share
    /// that went away half way -- or was stopped. Such an index is still
    /// used for this open, as what was read, but it is not the recording's
    /// and is not to be kept as it: see [`crate::SeekIndex::save`].
    pub whole: bool,
    /// The H.264 parameter sets the walk met in band, where the recording is
    /// in start codes and the walk read it to its end. See
    /// [`crate::Source::sets_restated`].
    pub sets: Option<Vec<(u64, Vec<u8>)>>,
}

/// How far through a source is, as a fraction, told to whoever is waiting.
pub type OnProgress<'a> = &'a (dyn Fn(f64) + Sync);

/// What an index source is given to work with.
pub struct IndexInput<'a> {
    pub path: &'a str,
    pub video: &'a VideoInfo,
    /// Container start time; access point times are rebased against it.
    pub start_time: f64,
    /// A demuxer already open on the source.
    pub ictx: crate::input::Demux,
    /// Where to say how far through the read is, if anyone is listening.
    ///
    /// Only the walk has anything to report: the sources that read a table
    /// the container already holds are done before a bar could be drawn.
    pub on: Option<OnProgress<'a>>,
    /// Asked as the walk goes, where somebody may want it to stop: the list
    /// window's reading of a row that has since been taken out of the list.
    pub stop: Option<&'a (dyn Fn() -> bool + Sync)>,
}

pub trait IndexSource {
    fn name(&self) -> &'static str;
    fn build(&self, input: IndexInput) -> Result<Index>;
}

/// Read every packet and work the index out from first principles.
///
/// Decode order is what exposes leading pictures: a picture that follows an I
/// picture in decode order but presents *before* it references the previous
/// GOP. Each packet's reference flag is read in the same pass, which is what
/// makes `droppable` exact.
pub struct PacketScan;

impl IndexSource for PacketScan {
    fn name(&self) -> &'static str {
        "packet scan"
    }

    fn build(&self, input: IndexInput) -> Result<Index> {
        let IndexInput {
            path,
            video,
            start_time,
            ictx,
            on,
            stop,
        } = input;
        crate::seek_index::opened(path);
        walk(video, start_time, ictx, on, |_| Ok(()), stop)
    }
}

/// The walk itself, with each entry picture offered to `entry` as it goes by.
///
/// One read where there would otherwise be two. The index needs every packet
/// and decodes none of them; the thumbnail track needs only the key ones and
/// decodes all of those -- so run apart they are two full sequential reads of
/// the same recording. The second one is nearly free where the machine still
/// has the file in its page cache and is a second transfer where it does not,
/// which a recording on a share always is. Handing the key packets out from
/// here lets a caller that wants both pay for one read; see
/// [`crate::scan_with_pictures`].
///
/// `entry` is offered the packet, not the picture: what to do with it --
/// decode it, count it, ignore it -- is the caller's business, and this file
/// has no decoder in it. It is offered *both* packets of a field-coded entry
/// picture, the marked half and the unmarked one behind it, because half of a
/// picture is not one and a decoder handed only the marked half gives nothing
/// back at all. See [`crate::EntryPictures`].
pub fn walk(
    video: &VideoInfo,
    start_time: f64,
    mut ictx: crate::input::Demux,
    on: Option<OnProgress>,
    mut entry: impl FnMut(&ff::Packet) -> Result<()>,
    stop: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<Index> {
    let stream_index = video.stream_index;
    let time_base = video.time_base;
    let codec = video.codec.clone();
    let framing = video.framing;
    let vc1 = video.vc1.as_ref();
    // **From the head the cut reads.** A Matroska file with WebVTT in it
    // whose open already lost some of the head -- a block libavformat cannot
    // parse costs the rest of its cluster while the open looks ahead with
    // every stream on -- is read by the cut from a seek to the head, and the
    // walk read on from the open: on an eight-second recording off a video
    // site the clusters it never saw read as pictures held on screen, the
    // recording was called one whose pictures vary, and the cut wrote its
    // .mkv with no rate and re-encoded at a rate the lost bytes left low.
    // The cut's own rule decides; see [`crate::sound::sought_at_head`].
    let url = unsafe {
        let u = (*ictx.as_ptr()).url;
        (!u.is_null()).then(|| std::ffi::CStr::from_ptr(u).to_string_lossy().into_owned())
    };
    // What the recording is as the walk begins, for an index of it to be kept
    // as: see [`crate::seek_index::opened`]. Asked of a file by the name the
    // demuxer was given, for the walk that comes with the pictures, which is
    // not handed the name the recording goes by. A name inside an image or a
    // disc's folder is noted by the index source that is handed it.
    if let Some(file) = url.as_deref().map(|u| u.strip_prefix("file:").unwrap_or(u)) {
        if std::path::Path::new(file).is_file() {
            crate::seek_index::opened(file);
        }
    }
    if url.is_some_and(|u| crate::sound::sought_at_head(&ictx, &u)) {
        let target = crate::input::head_seek(&ictx);
        // Refused where the seek fails -- a file with no index (Cues), one
        // written to a pipe, above all: the head the open lost cannot be
        // read again, and a cut read on from the open would lose it without
        // a word. Said as no more than is known: the branch is also taken
        // where the check of the open could not be made, and a seek can fail
        // for other reasons.
        ictx.seek(target, ..target).map_err(|e| {
            anyhow!(
                "seek to the head failed: {e} (the head of this Matroska file with WebVTT has \
                 to be read again, as its open can lose part of it to a WebVTT block it cannot \
                 read, and the seek there failed -- as it does in a file with no index (Cues), \
                 one written to a pipe)"
            )
        })?;
    }
    // Only the pictures are counted here, and on some recordings a stream
    // left switched on costs the pictures. After the one seek above, for
    // the reason given at [`crate::input::keep_only`].
    //
    // **And the sound, where nothing says how long the recording is.** A
    // browser's recorder writes a WebM with no length in it, and can go on
    // with the microphone after the screen share has stopped. The length is
    // then what this read finds, and off the pictures alone 25 s of them
    // under 40 s of sound opened as 25 s: `--cut 5-10` left the last 15 s of
    // the sound out without a word. The bytes are read either way.
    let sounds: Vec<usize> = if states_no_length(&ictx) {
        ictx.streams()
            .filter(|s| s.parameters().medium() == ff::media::Type::Audio)
            // Not a track no cut carries: see `outline_of`'s `audios`.
            .filter(|s| s.parameters().id() != ff::codec::Id::None)
            .map(|s| s.index())
            .collect()
    } else {
        Vec::new()
    };
    let mut kept = vec![stream_index];
    kept.extend(&sounds);
    crate::input::keep_only(&mut ictx, &kept);
    let mut sound_runs = vec![SoundRuns::default(); sounds.len()];

    // How far there is to read. Asked of the byte stream rather than of
    // the file, because what is open is not always a file: a DVD title is
    // a range of sectors inside a VOB, or several VOBs joined, and only
    // the demuxer's own reader knows how long that adds up to. `None`
    // where it cannot say -- a pipe, a stream -- and then nothing is
    // reported rather than a fraction of an unknown.
    let total = on.and_then(|_| unsafe {
        let pb = (*ictx.as_ptr()).pb;
        if pb.is_null() {
            return None;
        }
        match ff::ffi::avio_size(pb) {
            n if n > 0 => Some(n as f64),
            _ => None,
        }
    });

    let mut packets: Vec<PacketView> = Vec::new();
    let mut entries = crate::EntryPictures::new(video);
    let mut pulldown = false;
    // What the pictures weigh. Free here -- the walk is holding every packet
    // already -- and there is nowhere else to learn it: a transport stream
    // declares no bit rate per stream, and the container's overall figure
    // counts the sound and the tables in with the pictures.
    let mut video_bytes: u64 = 0;
    // How far through is worked out from the byte the packet came from and
    // not from a count of packets. The count was one in a couple of
    // thousand, which is a dozen a second on a broadcast recording and was
    // chosen for that -- but a packet is one picture where the stream is a
    // Blu-ray's, and on a 617 MB clip that same count came to **five**
    // reports for the whole pass. A bar that stands still and then jumps.
    // What is offered is throttled where it is decided, in [`crate::Told`].
    let mut told = crate::Told::new();
    let mut seen: u64 = 0;
    // The instants pictures are shown at, a frame apiece, for [`varies`].
    //
    // **A field-coded frame is two packets with a time apiece.** A recorder's
    // PAFF hands each field over on its own, and each carries its own
    // presentation time, half a frame after the one before -- 1501 and 1502
    // ticks in turn at 29.97 -- so every other gap was shorter than half a
    // frame and every such recording read as one whose pictures come faster
    // than its rate: "the pictures vary", and the cut planned without the
    // grid. The second field of a pair is the first's other half, not a
    // picture of its own, and is left out here. Asked only of a stream whose
    // sequence allows fields at all (`field_shape`), which is a handful.
    let mut shown: Vec<f64> = Vec::new();
    let mut hidden: Vec<(f64, u64)> = Vec::new();
    // When the first picture no edit list hides is shown.
    let mut opens = f64::INFINITY;
    // When the first picture of each later edit is shown: one after hidden
    // pictures, a key among them or itself one (every edit is handed over
    // from a key picture on). Then whether any was hidden since the last one
    // shown, and whether a key was.
    let mut edits: Vec<f64> = Vec::new();
    let (mut run, mut run_key) = (false, false);
    let mut pairs = FieldPairs::default();
    // Whether any picture came as a field, which takes `shown` out of
    // [`closest`]'s hands; see there.
    let mut in_fields = false;
    // The sequence the slices are read by, as the stream restates it in
    // front of its entry points. **Not only the one it opened on:** a cut of
    // a recorder's PAFF recording opens on the encoder's MBAFF pictures, with
    // a four-bit `frame_num`, and goes on into the recorder's fields with an
    // eight-bit one. Read by the first, the fields' `field_pic_flag` was a
    // bit of their `frame_num`: no pair was found, and the cut still read as
    // one whose pictures vary. See `copy_segment` in [`crate::cut`].
    let mut shape = video.field_shape;
    // Whether the leading reference pictures of each entry point are needed
    // by what follows them; see [`crate::leadrefs`].
    let mut judge = crate::leadrefs::Judge::new(&codec, framing);
    let mut untimed = crate::preview::Untimed::new(video);
    // The sets restated in band, for a copy, a still or a check that opens
    // on a key picture carrying none. See [`crate::cut::SetsMet`].
    let mut sets = (codec == "h264" && framing == bitstream::NalFraming::AnnexB)
        .then(crate::cut::SetsMet::default);
    let mut reading = untimed.paired(ictx.read_packets(), stream_index);
    while let Some((s, p, doubted)) = reading.read() {
        seen += 1;
        if seen.is_multiple_of(256) {
            // Asked on the same count as the progress, but not behind it: a
            // pass with nobody watching still has to be stoppable.
            if let Some(f) = stop {
                if f() {
                    bail!("abandoned");
                }
            }
            if let Some(total) = total {
                let pos = p.position();
                if pos > 0 {
                    told.at(on, (pos as f64 / total).clamp(0.0, 1.0));
                }
            }
        }
        if s.index() != stream_index {
            if let Some(k) = sounds.iter().position(|&i| i == s.index()) {
                if let Some(at) = p.pts().or(p.dts()) {
                    let tb = f64::from(s.time_base());
                    let from = at as f64 * tb - start_time;
                    sound_runs[k].see(from, from + p.duration().max(0) as f64 * tb);
                }
            }
            continue;
        }
        video_bytes += p.size() as u64;
        if let (Some(met), Some(d)) = (sets.as_mut(), p.data()) {
            met.see(p.position() as i64, d);
        }
        // A picture whose packet carries no time is counted where its order
        // puts it, as the cut copies it there: see
        // [`crate::preview::Untimed`]. Left out, an H.264 `.mpg` was a
        // picture short in every eleven and read as one whose pictures vary.
        // Asked of every packet in file order, here, so that `entry` is given
        // that time too.
        let placed = untimed.pts_of(&p, doubted);
        // Before the timestamp is asked for, not after: the second field of a
        // pair often carries none, and a packet with no timestamp is nothing
        // to the index but is still half of a picture to a decoder. **One
        // with no time that its order places is handed on with that time**,
        // as the two-pass thumbnail read ([`crate::thumbs`]) places it: handed
        // on with none, the one-pass read's decoder gave the key picture of an
        // H.264 `.mpg` back with none, and it had no thumbnail and no scene.
        if entries.step(&p) != crate::Step::Skip {
            match placed.filter(|&t| p.pts() != Some(t)) {
                Some(pts) => {
                    let mut timed = p.clone();
                    timed.set_pts(Some(pts));
                    entry(&timed)?;
                }
                None => entry(&p)?,
            }
        }
        // Before the timestamp too, so that a second field carrying none
        // still closes the pair it belongs to.
        let second_half = video.field_shape.is_some() && {
            if let Some(restated) =
                p.data().and_then(|d| bitstream::restated_field_shape(&codec, d, framing))
            {
                shape = restated;
            }
            let field = p
                .data()
                .is_some_and(|d| bitstream::is_field_picture(d, &codec, framing, shape.as_ref()));
            in_fields |= field;
            let at = p.pts().map(|pts| pts as f64 * time_base - start_time);
            let (second, was_first) = pairs.step(field, at, video.frame_duration());
            shown.extend(was_first);
            second
        };
        // Every packet, a second field with no time of its own as well: the
        // judge follows the pictures a decoder holds, and a field is one.
        // An entry point is one only where it has a time, as below.
        // (By the time its order gives it, where its own is the next one's.)
        let at = p.pts().and(placed).map(|pts| pts as f64 * time_base - start_time);
        if let Some(d) = p.data() {
            judge.feed(packets.len(), p.is_key() && at.is_some(), at, d);
        }
        // Placed above.
        let Some(pts) = placed else { continue };
        let reference = p
            .data()
            .map(|d| bitstream::is_reference(d, &codec, framing, vc1))
            .unwrap_or(true);
        if !pulldown {
            // A picture shown for anything other than two fields is a
            // stream that is not constant frame rate, whatever its
            // container says. Asked of every picture until one says so,
            // because the pattern does not start at the first one.
            pulldown = p
                .data()
                .map(|d| bitstream::display_fields(d, &codec, vc1) != 2)
                .unwrap_or(false);
        }
        let view = PacketView {
            pts: pts as f64 * time_base - start_time,
            // A picture placed by its order, as one that came with no time:
            // the next picture's time it came with is no decode time of its.
            dts: match p.pts() {
                Some(own) if own == pts => p.dts().unwrap_or(pts),
                _ => pts,
            } as f64
                * time_base
                - start_time,
            dts_stated: p.dts().is_some() && p.pts() == Some(pts),
            key: p.is_key(),
            reference,
            pos: p.position() as i64,
            unreferenced: None,
            hidden: crate::hidden_by_edit(&p),
        };
        // Nor one an edit list hides, which would stand among the shown ones
        // of the edit beside it. Those ahead of the recording's start are
        // counted as they always were, being where nothing else is.
        let unseen = view.hidden;
        if unseen {
            run = true;
            run_key |= view.key;
        } else {
            if run && opens.is_finite() && (run_key || view.key) {
                edits.push(view.pts);
            } else if let Some(first) = edits.last_mut() {
                *first = first.min(view.pts);
            }
            (run, run_key) = (false, false);
            opens = opens.min(view.pts);
        }
        if unseen && view.pts >= 0.0 {
            hidden.push((view.pts, p.size() as u64));
        } else if !second_half {
            shown.push(view.pts);
        }
        packets.push(view);
    }
    let whole = reading.inner().finished().is_ok();
    drop(reading);
    // But one alone at the end, hidden by a muxer that gave the last picture
    // no length, as it always was: see [`crate::EditKeys`]. What the others
    // weigh is no part of what the shown ones do.
    video_bytes -= hidden.iter().map(|h| h.1).sum::<u64>();
    let last = shown.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // Those ahead of the start neither, once any other is hidden: a track that
    // opens after the sound left a gap between them and its first picture, and
    // a second edit's stand among the first's on another beat. A clip of three
    // seconds was called one whose pictures vary for either.
    if opens.is_finite() && !(hidden.is_empty() || (hidden.len() == 1 && hidden[0].0 > last)) {
        shown.retain(|&t| t >= opens);
    }
    hidden.retain(|&(t, _)| t > last);
    if let [(only, size)] = hidden[..] {
        shown.push(only);
        video_bytes += size;
    }
    for (id, free) in judge.finish(whole) {
        if let Some(p) = packets.get_mut(id).filter(|p| p.key) {
            p.unreferenced = Some(free);
        }
    }

    // The last picture to be shown, which is not the last to arrive. Of the
    // frames in `shown`: the second field of the last pair is shown half a
    // frame after the pair begins, and taken for a picture of its own it
    // put the end half a frame past the last one.
    //
    // **Not a picture shown far after both of its neighbours in decode
    // order**, which only damage does: one picture of a broadcast `.ts` whose
    // PES time was hit, at 4503 s in a 90 s recording, made it 4501 s long,
    // and every rate taken over that length 50 times too low (`--fit` priced
    // the cut as fitting as it was). A picture after a long hold has the one
    // after it close, the last has none after it, and at a clock that jumps
    // the pictures on its far side are close to each other.
    //
    // **And not one decoded in its place**, its decode time between its
    // neighbours': the last picture of an encode with B pictures is decoded
    // before the B pictures shown ahead of it, and after a still longer than
    // [`STRAY`] -- a screen recording ending on one -- it was taken for
    // damage: the recording read 3.96 s long for 124, and a cut of it lost
    // the still and its last picture. The damage measured hits the decode
    // time as well (-11552 s there). See [`strays`] for damage that does not.
    //
    // **Such a picture is given the time it is copied at** ([`stray_at`],
    // asked as the copy asks it), not left out: an I picture hit that way is
    // an entry point, and kept at its damaged time it ended the copy of a
    // range before it nowhere -- the copy, which puts the picture back in
    // its place, never met it, and `--keep 30-40.7` of a 90 s recording
    // copied on to the end of it. In `shown` as well, where it was one
    // picture 4400 s on.
    for (i, at) in strays(&packets, video.frame_duration()) {
        let raw = packets[i].pts;
        if let Some(s) = shown.iter_mut().find(|s| **s == raw) {
            *s = at;
        }
        packets[i].pts = at;
    }
    let end = shown
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .into_finite()
        .map(|t| t + video.frame_duration());
    // Over the pictures' own span, not the container's: a recording whose
    // sound runs past its last picture would otherwise read as thinner than
    // it is. A span of nothing gives no rate at all rather than infinity.
    //
    // **From the first of them, where they begin well after the sound** (a
    // call whose camera came on late): over the time before it too, six
    // seconds re-encoded 30 s into such a recording came out at 36 dB for 46.
    // The part of a second any broadcast opens on is left in, as it was, and
    // so is what is under a twentieth of the whole.
    let first = shown.iter().copied().fold(f64::INFINITY, f64::min);
    let late = end.filter(|&end| first > (end / 20.0).max(1.0)).map_or(0.0, |_| first);
    let bit_rate = end
        .map(|end| end - late)
        .filter(|span| *span > 0.0)
        .map(|span| video_bytes as f64 * 8.0 / span)
        .filter(|r| r.is_finite() && *r > 0.0);
    // The recording's end, where the sound runs on past the pictures' and
    // no container says so; see `sounds`. By more than a picture: less is
    // the last frame of sound overhanging, and the length stays as it was.
    let end = end.map(|pictures| {
        let sound = sound_runs.iter().map(|r| r.end_past(pictures)).fold(pictures, f64::max);
        if sound > pictures + video.frame_duration() { sound } else { pictures }
    });
    // In the order they are shown, which for this question is the only
    // order there is: what is being asked is how long each picture is on
    // screen, and a picture is on screen until the next one shown replaces
    // it.
    shown.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let fd = video.frame_duration();
    let paced = closed_up(&shown, &edits);
    let paced = if in_fields { without_lone_fields(&paced, fd).into() } else { paced };
    Ok(Index {
        points: points_from(&packets, &codec),
        leading_known: true,
        pulldown: Some(pulldown),
        variable: Some(varies(&paced, fd)),
        // **Not where the pictures came as fields.** A field-coded
        // recording's pictures are read off the pairs above, and one field
        // lost to damage (a recorder's 1080i with a dropout) leaves its
        // partner without one: the pairs after it are counted from their
        // second fields, half a frame on, and that one gap of half a frame
        // was the closest two pictures came. It took a PAFF title off its
        // average, which `VideoInfo::off_the_average` keeps it on: a 24p
        // reel joined to it was laid at its own instants (709 packets
        // against 828) and its cuts planned to a quarter of a frame.
        closest: if in_fields { None } else { closest(&shown) },
        bit_rate,
        end,
        whole,
        // Only of a walk that read to the end: a key picture past where it
        // stopped is no point of this index, but one read again from a
        // stopped walk's points is not to be answered for by half the file.
        sets: sets.filter(|_| whole).and_then(crate::cut::SetsMet::finish),
    })
}

/// The stretches a track's sound comes in, for how far it runs on past the
/// pictures of a recording whose container says no length (see [`walk`]).
///
/// **Not the last packet's time as it stands.** One wrong stamp there -- a
/// block's, or a cluster's with all the blocks in it -- would have made a
/// recording of half a minute hours long. A packet more than [`Self::APART`]
/// from the end of the one before it, either way, begins another stretch, and
/// a stretch is followed only from where the recording is known to have got
/// to, and only over a silence it is not dwarfed by -- unless the sound goes
/// on from it: what is read after a wrong stamp is back in front of it. (A
/// recorder that sends nothing for a muted microphone leaves such stretches:
/// a few words after a quarter of a minute of nothing.)
#[derive(Clone, Default)]
struct SoundRuns(Vec<(f64, f64)>);

impl SoundRuns {
    /// A second: a recorder that sends nothing in a silence still sends a
    /// packet every 0.4 s (Opus).
    const APART: f64 = 1.0;
    /// The silence a stretch of any length is followed over.
    const SILENCE: f64 = STRAY;
    /// The silence the last stretch is followed over where it is more than a
    /// packet or two ([`Self::APART`]): nothing is read after it to say.
    const PAUSE: f64 = 60.0;
    /// The stretch that is followed over any silence: longer than a Matroska
    /// cluster can be (its blocks count 32.8 s from its time at most).
    const LONG: f64 = 35.0;

    fn see(&mut self, from: f64, to: f64) {
        match self.0.last_mut() {
            Some(run) if (from - run.1).abs() <= Self::APART => run.1 = to,
            _ => self.0.push((from, to)),
        }
    }

    /// Where the sound ends, `pictures` being where the pictures do; that
    /// where the sound is over by then.
    fn end_past(&self, pictures: f64) -> f64 {
        self.0.iter().enumerate().fold(pictures, |reached, (i, &(from, to))| {
            let (silence, lasts) = (from - reached, to - from);
            let gone_on = match self.0.get(i + 1) {
                Some(&(next, _)) => next >= to,
                None => lasts >= Self::APART && silence <= Self::PAUSE,
            };
            if silence <= Self::SILENCE.max(lasts) || lasts >= Self::LONG || gone_on {
                reached.max(to)
            } else {
                reached
            }
        })
    }
}

/// Whether the container leaves the recording's length unsaid: a Matroska or
/// WebM written live, an MP4 whose header holds noughts. **Not an MPEG
/// program or transport stream**, which never says it: libavformat measures
/// one, over the sound as well, and where it declines to (a recorder's clip
/// whose clock restarts) the length is settled off the seams. An FLV written
/// live is not seen here either: libavformat takes its last tag's time.
fn states_no_length(ictx: &crate::input::Demux) -> bool {
    (crate::container_duration(ictx) <= 0.0 || length_guessed(ictx))
        && !ictx.format().name().split(',').any(|n| matches!(n.trim(), "mpeg" | "mpegts"))
}

/// Whether the length libavformat gives is its guess off the bit rates the
/// codecs name, the container having stated none. The rate is a codec's
/// nominal one, not what was written: 40 s of a Matroska written live came to
/// 110 s in MJPEG, 305 s in ProRes and half a second in MPEG-1 (whose header
/// said "variable" as a rate). No better than no length at all.
pub(crate) fn length_guessed(ictx: &crate::input::Demux) -> bool {
    unsafe {
        (*ictx.as_ptr()).duration_estimation_method
            == ff::ffi::AVDurationEstimationMethod::AVFMT_DURATION_FROM_BITRATE
    }
}

/// How far, in seconds, a picture has to be shown after (or before) both of
/// its neighbours in decode order before its time is asked about as damage
/// rather than the recording's. See [`walk`] and [`is_stray`].
///
/// **Five seconds, not sixty.** A reception fault flips one bit of a PES
/// time, so the damage comes in powers of two of 90 kHz ticks: 5.8, 11.7,
/// 23.3 and 46.6 s were all short of the sixty this once was, and one B
/// picture of a broadcast hit 30 s on ended the copy of `--keep 50-70`
/// there (321 of its 599 pictures). What is asked once a picture is that
/// far out is the same as at sixty -- the pictures decoded after it
/// ([`REORDERED`] of them) shown before it too -- and no hold, gap or
/// reordering of an ordinary recording meets that: the pictures decoded
/// after a long still are shown after it. Five seconds is well past the
/// most any stream reorders (sixteen frames).
pub(crate) const STRAY: f64 = 5.0;

/// How far a picture decoded out of place (see [`decoded_in_place`]) has to
/// be shown after both of its neighbours to be damage on that alone, as it
/// was before [`STRAY`] came down: a transport stream that states no decode
/// time on its PES has libavformat hand the shown time over for one, and a
/// P picture after a hold then reads as out of place by the B pictures
/// shown ahead of it. Under this, such a picture is judged by what is
/// decoded after it, as one in its place is.
pub(crate) const OUT_OF_PLACE: f64 = 60.0;

/// Whether a picture read at `t` after one at `before` (as that one was put
/// back) is to be asked about as damage at all: shown more than [`STRAY`]
/// after it or before it. Every reader asks this before it asks
/// [`stray_at`] (or [`stray_shown_at`]), so that they all ask of the same
/// pictures.
pub(crate) fn far_from(t: f64, before: f64) -> bool {
    (t - before).abs() > STRAY
}

/// The pictures of [`walk`] whose shown time is damage rather than the
/// recording's, by their place in `packets`, with the time each is put back
/// at: see [`stray_at`], which is asked of each in decode order, with the
/// times already put back before it.
fn strays(packets: &[PacketView], fd: f64) -> Vec<(usize, f64)> {
    let mut recent: std::collections::VecDeque<f64> = std::collections::VecDeque::new();
    let mut found = Vec::new();
    for (i, it) in packets.iter().enumerate() {
        let mut t = it.pts;
        if recent.front().is_some_and(|&before| far_from(t, before)) {
            let after: Vec<f64> = packets[i + 1..].iter().take(REORDERED).map(|p| p.pts).collect();
            // Out of place only by decode times the demuxer stated: one put
            // in from a shown time is no decode time. A slide show in
            // Matroska, 70 s a picture with B pictures, has none on its first
            // pictures, and its first P picture -- decoded before the B shown
            // ahead of it -- read as out of place by the I picture's shown
            // time and was moved 11.7 s back. A shown time is never before
            // its decode time, so the one after it may stand in.
            let stated = |p: &PacketView| p.dts_stated.then_some(p.dts);
            let in_place = decoded_in_place(
                i.checked_sub(1).and_then(|j| stated(&packets[j])),
                stated(it),
                packets.get(i + 1).map(|p| p.dts),
            );
            let before: Vec<f64> = recent.iter().copied().collect();
            if let Some(at) = stray_at(t, Some(it.dts), in_place, fd, &before, &after) {
                found.push((i, at));
                t = at;
            }
        }
        recent.push_front(t);
        recent.truncate(REORDERED);
    }
    found
}

/// Whether a picture is decoded in its place, for [`is_stray`]: its own
/// decode time (`own`) between that of the picture decoded before it
/// (`before`) and that of the one decoded after it (`next`, or that one's
/// shown time where it has none: a shown time is never before its decode
/// time). **Only decode times the demuxer stated** go in as `before` and
/// `own`: a Matroska's first pictures, and the first after a seek, have none,
/// and a shown time put in for one made a slide show's P picture (70 s a
/// picture, B pictures) read as out of place. In place where any is missing.
/// Asked by every reader that reads in decode order -- the walk
/// ([`strays`]), the copy, the re-encode and the conform readers (see
/// `stray_place` in [`crate::cut`]) and the planner -- so that they judge a
/// picture alike.
pub(crate) fn decoded_in_place(before: Option<f64>, own: Option<f64>, next: Option<f64>) -> bool {
    match (before, own, next) {
        (Some(before), Some(own), Some(next)) => before <= own && own <= next,
        _ => true,
    }
}

/// Where a read that stops on the pictures' clock stops, past one picture
/// whose time alone is damage.
///
/// A look back for the subtitles up where a range opens reads until a
/// picture is shown past where it is to stop. One key picture of a broadcast
/// whose PES time was hit, 4444 s on, is past any such stop, and the read
/// ended there: the caption standing where the range opened was not carried.
/// **A picture more than [`STRAY`] past the stop is passed over once**; the
/// next one shown before the stop again puts the read back on its way. A
/// clock that really jumps is past the stop at the next picture too, and the
/// read stops there -- one picture later. Ordinary reads never meet it: the
/// first picture past a stop is within a frame or two of it.
#[derive(Default)]
pub(crate) struct PastStop {
    /// Whether the last picture read was one passed over.
    passed: bool,
}

impl PastStop {
    /// Whether the read ends at a picture shown at `t`: `past` is the
    /// reader's own test of `t` against its `stop`.
    pub(crate) fn ends(&mut self, t: f64, stop: f64, past: bool) -> bool {
        if !past {
            self.passed = false;
            return false;
        }
        if t - stop > STRAY && !self.passed {
            self.passed = true;
            return false;
        }
        true
    }
}

/// Whether a picture shown at `t` has a time that is damage rather than the
/// recording's: shown more than [`STRAY`] after both of its neighbours in
/// decode order (`before` the one decoded before it, as it was put back;
/// `after` the pictures decoded after it, in order), and either decoded out
/// of place (`in_place` false: its decode time is not between theirs) and
/// more than [`OUT_OF_PLACE`] after them, or shown after a picture decoded
/// [`REORDERED`] places later.
///
/// **The second is for damage that hits only an I or P picture's shown
/// time.** Such a picture carries a decode time of its own, which the damage
/// can leave alone; decoded in its place, it passed for the last picture
/// after a long still (see [`walk`]). One I picture of an SD broadcast hit
/// that way, 4444 s ahead, made a 90 s recording 4484 s long. What tells them
/// apart is what is decoded after it. After the last picture of an encode
/// come only the B pictures shown ahead of it, as many as the stream
/// reorders; after a long still mid-recording, the pictures decoded next
/// are shown after it. The damaged one has the rest of the recording after
/// it, shown before it.
///
/// **Where the recording ends before [`REORDERED`] pictures more** (`after`
/// is shorter: whoever asks hands over that many where there are), more than
/// [`TAIL`] of them all shown that far before it say the same: no stream
/// reorders that many. A picture hit in the last two seconds of a broadcast
/// kept its time, and a cut of the end of it ended there.
///
/// One rule for the walk ([`strays`]), the copy and the re-encode (see
/// `stray_place` in [`crate::cut`]) and the check ([`crate::verify`]), so
/// that a picture the copy puts back is one the walk did.
pub(crate) fn is_stray(t: f64, before: f64, after: &[f64], in_place: bool) -> bool {
    let Some(&next) = after.first() else { return false };
    let lead = t - before.max(next);
    if lead.is_nan() || lead <= STRAY {
        return false;
    }
    if !in_place && lead > OUT_OF_PLACE {
        return true;
    }
    // Shown after them at all: the lead above is what says how far.
    match after.get(REORDERED - 1) {
        Some(&later) => later < t,
        None => after.len() > TAIL && after.iter().all(|&a| a < t),
    }
}

/// Whether a picture shown at `t` has a time damaged **backwards** -- a stamp
/// in the past -- rather than the recording's: shown more than [`STRAY`]
/// before both of its neighbours in decode order (`recent` the pictures
/// decoded before it, the last first, as put back; `after` those decoded
/// after it) and before the picture decoded [`REORDERED`] places before it.
///
/// The mirror of [`is_stray`]. A P picture of an SD broadcast stamped 35 s
/// back was taken by the copy for a leading picture of the entry point
/// before it and left out, and the rest of its GOP decoded wrong (`--keep
/// 39-41`: 9 pictures). **A clock that really goes back** -- a recorder's
/// seam, a channel switch, a program stream that starts again, a wrap --
/// takes the pictures after it back with it, so the one decoded next is
/// shown near it, and it is never this. **A B picture shown long before the
/// reference decoded ahead of it** -- a slide show with B pictures -- has the
/// pictures decoded before that reference shown before it. No stream shows
/// a picture before one decoded that many places earlier.
///
/// **Where fewer than [`REORDERED`] were decoded before it** -- the head of
/// the recording, or the head of a read that began at an entry point -- more
/// than [`TAIL`] of them all shown that far after it say the same; with
/// fewer, its time stands. A copy that begins just before such a picture
/// therefore leaves it as it always did (see `stray_place` in
/// [`crate::cut`]).
pub(crate) fn is_stray_back(t: f64, recent: &[f64], after: &[f64]) -> bool {
    let (Some(&before), Some(&next)) = (recent.first(), after.first()) else { return false };
    let lag = before.min(next) - t;
    if lag.is_nan() || lag <= STRAY {
        return false;
    }
    match recent.get(REORDERED - 1) {
        Some(&earlier) => earlier > t,
        None => recent.len() > TAIL && recent.iter().all(|&r| r > t),
    }
}

/// Whether a picture shown at `t`, in the order a decoder hands the pictures
/// back, between one shown at `before` and one at `next`, has a time that is
/// damage: more than [`STRAY`] after both or before both. In that order
/// every picture of a recording is shown after the one before it, up to the
/// few a decoder that guessed its delay short hands back early; a clock that
/// jumps either way takes the picture after it along. The readers that see
/// only what a decoder hands back -- the seam window, the proxy, the flat
/// and logo passes -- ask this; those that read packets ask [`stray_at`].
pub(crate) fn is_stray_shown(t: f64, before: f64, next: f64) -> bool {
    let lead = t - before.max(next);
    let lag = before.min(next) - t;
    lead > STRAY || lag > STRAY
}

/// Where a picture of [`is_stray_shown`] belongs: the first slot of the
/// picture rate (`fd`) out from the one before it that neither neighbour is
/// shown in. `None` where its time is the recording's. **Within
/// [`OUT_OF_PLACE`] of them, and backwards, only where a slot is open
/// between the two** -- the gap damage leaves -- as [`stray_at`] asks it: a
/// time a demuxer worked out with no slot for it stands.
pub(crate) fn stray_shown_at(t: f64, before: f64, next: f64, fd: f64) -> Option<f64> {
    if !is_stray_shown(t, before, next) {
        return None;
    }
    let far = t - before.max(next) > OUT_OF_PLACE;
    // Not where the two are on two clocks either (see [`together`]): a
    // clock that goes back to a still.
    if !far && (next - before < 1.5 * fd || !together(t, &[before], &[next], fd)) {
        return None;
    }
    Some(slot(None, before, fd, &[before], &[next]))
}

/// Where a picture read at `t` really belongs, when [`is_stray`] or
/// [`is_stray_back`] says its time is damage: `None` where it is the
/// recording's. `recent` are the pictures' times decoded before it (the last
/// first, as put back), `after` those decoded after it, in order --
/// [`REORDERED`] of them, or all there are where the recording ends first --
/// and `dts` its own decode time.
///
/// The place is the first slot of the picture rate (`fd`), from the
/// picture's own decode time (where that is not damaged too) or from the
/// picture before it, that no picture read either side of it is shown in.
///
/// **Near the end of the recording** (fewer than [`REORDERED`] after it, so
/// that [`is_stray`] cannot tell it from the last picture after a long
/// still) it is damage only where the pictures around it leave its slot
/// open between them: see [`tail_gap`].
pub(crate) fn stray_at(
    t: f64,
    dts: Option<f64>,
    in_place: bool,
    fd: f64,
    recent: &[f64],
    after: &[f64],
) -> Option<f64> {
    let before = *recent.first()?;
    let after = &after[..after.len().min(REORDERED)];
    // Its own decode time where that is not damaged too: a picture is never
    // shown before it is decoded, so its place is from there on. Where it is
    // -- a B picture's PES carries no decode time, and libavformat hands its
    // shown time over for one -- the place is the one nearest the picture
    // decoded before it, on either side: the first B decoded after its
    // reference is shown before that reference, and looked for only after
    // it, it went in 64 pictures late, on another picture's slot (bsfuji,
    // `--keep 50-70`: 534 of 599 pictures decoded). A time damaged backwards
    // has its decode time after it, and is placed the second way.
    let own = dts.filter(|&d| d <= t - STRAY && d >= before - 1.0);
    if is_stray(t, before, after, in_place) {
        // **Within [`OUT_OF_PLACE`], only into the gap it left.** Damage
        // leaves the picture's own slot open among the pictures around it.
        // A time a demuxer worked out rather than read can stand ahead of
        // the pictures after it with no slot open for it: the last P picture
        // of the first of two MPEG-4 encodes joined in an `.avi`, its B
        // pictures cut off at the join, is handed the file's end by
        // libavformat (12 s in a 12 s file, 6 s on), and put on the first
        // free slot past the pictures read it went in on top of another
        // picture's. Its time stands, as it always did.
        let lead = t - before.max(after[0]);
        if lead <= OUT_OF_PLACE {
            if !together(t, recent, after, fd) {
                return None;
            }
            return gap(own, before, fd, recent, after);
        }
        return Some(slot(own, before, fd, recent, after));
    }
    if is_stray_back(t, recent, after) {
        if !together(t, recent, after, fd) {
            return None;
        }
        return gap(own, before, fd, recent, after);
    }
    tail_gap(t, own, fd, recent, after)
}

/// Whether the pictures read around a stray at `t` are on one clock, and it
/// alone off it, for [`stray_at`] within [`OUT_OF_PLACE`] and backwards: the
/// one decoded next shown no further than [`TAIL`] frames from the one
/// decoded before it (`recent`, the last first), none of `after` (the
/// pictures decoded after it) that far before that one, and none of either
/// within that of `t`.
///
/// **Damage moves one picture and leaves the pictures around it where they
/// were**: the ones decoded after it carry on from the one before it, none
/// shown further ahead of it than the stream reorders, and none near where
/// the damage put it. **A clock that really
/// goes back next to a hold** has them on two clocks. Two screen recordings
/// joined with `cat`, the second opening on a still of 8 s: its first
/// picture was shown more than five seconds before both the last picture of
/// the first (the clock went back) and the one decoded after it (the still),
/// and was put back into a gap among the first recording's last pictures,
/// 20 s on. The last picture of the first after a still of 8 s, the same
/// way: the second recording's pictures, decoded after it, were all shown
/// before it. A B picture of the second shown before a still of its own,
/// its reference decoded ahead of it after the still, among the first
/// pictures after the join: shown before every picture of the first, and
/// next to the second's pictures decoded before it. None of them was asked
/// about before [`STRAY`] came down from sixty seconds, and such a time
/// stands, as it did.
fn together(t: f64, recent: &[f64], after: &[f64], fd: f64) -> bool {
    let near = TAIL as f64 * fd;
    let (Some(&before), Some(&next)) = (recent.first(), after.first()) else { return true };
    (next - before).abs().partial_cmp(&near) != Some(std::cmp::Ordering::Greater)
        && !after.iter().any(|&a| a < before - near)
        && !recent.iter().chain(after).any(|&o| (o - t).abs() <= near)
}

/// The slots the pictures around a stray leave open, nearest `from` first
/// considered by the caller: a place where the pictures read either side of
/// it (`recent`, `after`) step twice as far as they do just before, one of
/// those steps short of the picture after the gap.
fn gaps_near(from: f64, fd: f64, recent: &[f64], after: &[f64]) -> Vec<f64> {
    let reach = 2.0 * REORDERED as f64 * fd;
    let mut near: Vec<f64> = recent
        .iter()
        .chain(after.iter())
        .copied()
        .filter(|o| o.is_finite() && *o >= from - reach - 4.0 * fd && *o <= from + reach)
        .collect();
    near.sort_by(f64::total_cmp);
    near.dedup();
    near.windows(3)
        .filter_map(|w| {
            let (a, b) = (w[1], w[2]);
            let at = b - (a - w[0]);
            (at - a >= 0.75 * fd && b - at >= 0.75 * fd).then_some(at)
        })
        .collect()
}

/// The gap a stray left among the pictures around it (see [`slot`]), where
/// there is one.
fn gap(own: Option<f64>, before: f64, fd: f64, recent: &[f64], after: &[f64]) -> Option<f64> {
    let from = own.unwrap_or(before);
    let gaps = gaps_near(from, fd, recent, after).into_iter();
    match own {
        Some(d) => gaps.filter(|&at| at >= d - fd / 4.0).reduce(f64::min),
        None => gaps.reduce(|x, y| if (y - from).abs() < (x - from).abs() { y } else { x }),
    }
}

/// The slot of a stray: from `own` (its decode time, where usable) on, or
/// out from `before` on both sides.
fn slot(own: Option<f64>, before: f64, fd: f64, recent: &[f64], after: &[f64]) -> f64 {
    let from = own.unwrap_or(before);
    // **The gap the pictures around it leave**, where there is one: a place
    // where the pictures read either side of it step twice as far as they do
    // just before, and it goes one of those steps short of the picture after
    // the gap. On a recording whose pictures are not all one frame long --
    // soft telecine, three fields and two by turns -- the frame grid from the
    // decode time is not the grid the pictures are shown on: an I picture of
    // a broadcast's film at 60.008 s went back at 59.991, and every picture
    // copied after it was half a frame late against the sound. On one frame
    // a picture it is the slot the grid below finds.
    if let Some(gap) = gap(own, before, fd, recent, after) {
        return gap;
    }
    let taken = |at: f64| recent.iter().chain(after.iter()).any(|&o| (o - at).abs() < fd / 2.0);
    // From the decode time on; or out from the picture before, nearest
    // first: 0, +1, -1, +2, -2 ...
    let step = |k: i64| match own {
        Some(_) => k,
        None => if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) },
    };
    let tries = if own.is_some() { 2 } else { 4 } * REORDERED as i64;
    (0..=tries)
        .map(|k| from + step(k) as f64 * fd)
        .find(|&at| !taken(at))
        .unwrap_or(before + fd)
}

/// **A picture near the end of the recording whose time alone is damage**:
/// fewer than [`REORDERED`] pictures decoded after it, every one of them
/// shown more than [`STRAY`] before it, as is the one decoded before it --
/// the shape of the last picture after a long still too, which [`is_stray`]
/// leaves alone. What tells the damaged one apart is the slot it leaves:
/// the last picture after a still is shown after every picture there is,
/// and the pictures around it run on without a gap up to where the still
/// begins; the damaged one leaves a gap among them, with pictures decoded
/// after it on both sides of it. One P picture of a broadcast hit 4444 s on
/// 0.8 s before its end made the recording 77 min long, and `--keep
/// 150-170` of it wrote 482 of 499 pictures.
///
/// The gap has to be one the picture could have been decoded into: after
/// every picture decoded before it, with the pictures decoded after it shown
/// before the gap first (its own B pictures) and the rest after it -- at
/// least two of them, and a reference among them shown after a picture
/// decoded later (the next group of pictures), or, on a stream that showed
/// no reordering in the pictures before it, any two. A gap a variable rate
/// leaves among the B pictures ahead of a last picture after a still does
/// not have that shape. `None` where there is no such gap: the time stands.
///
/// **On a stream that reorders, the gap has to come after one of its own B
/// pictures at least** (`k` of them before it). A screen recording drops
/// the pictures that repeat the one before, so its pictures leave a gap at
/// every one dropped; one that ends on a picture after a long still, with
/// the B pictures ahead of it running over such a gap, had that last
/// picture put back 23 s early, into the gap just ahead of all of its own B
/// pictures (x264 `--bframes 16`, `.ts`: a cut of the end wrote 100 of its
/// 101 pictures, and into `.mkv` showed the last one in the middle). A
/// reference hit by damage is decoded ahead of the B pictures it is shown
/// after, and they are shown before its slot. A gap after some of a last
/// picture's B pictures and before the rest takes a pyramid whose B
/// pictures are references in turn (`--b-pyramid strict`) and a picture
/// dropped just after its middle one. **Where no reordering was seen**,
/// nothing decoded after it may be shown before the gap: a recording only
/// fifteen pictures long, half a second and then a still, has too few
/// pictures before its last one to show that it reorders, and its B
/// pictures, all decoded after that last one, are shown before it.
fn tail_gap(t: f64, own: Option<f64>, fd: f64, recent: &[f64], after: &[f64]) -> Option<f64> {
    let before = *recent.first()?;
    let far = |o: f64| t - o > STRAY;
    let usable = (2..REORDERED).contains(&after.len()) && fd > 0.0;
    if !usable || !far(before) || !far(after[0]) || !after.iter().all(|&a| a < t) {
        return None;
    }
    let top = recent.iter().copied().filter(|r| r.is_finite()).fold(f64::NEG_INFINITY, f64::max);
    // Decode order, the last first: reordered where a picture decoded later
    // is shown before one decoded ahead of it.
    let reorders = recent.windows(2).any(|w| w[0] < w[1]);
    let mut gaps = gaps_near(own.unwrap_or(before), fd, recent, after);
    gaps.sort_by(f64::total_cmp);
    gaps.into_iter()
        .filter(|&at| at > top + fd / 4.0 && own.is_none_or(|d| at >= d - fd / 4.0))
        .find(|&at| {
            let k = after.iter().take_while(|&&a| a < at).count();
            let rest = &after[k..];
            // Its own B pictures before the gap where the stream reorders;
            // none where it does not, as none is shown ahead of it there.
            let own_first = if reorders { k > 0 && rest.windows(2).any(|w| w[1] < w[0]) } else { k == 0 };
            own_first && rest.len() >= 2 && rest.iter().all(|&a| a > at)
        })
}

/// More pictures than any stream decodes after one and shows ahead of it
/// (fields counted one by one, as [`walk`] counts them): what [`is_stray`]
/// asks of the end of a recording.
pub(crate) const TAIL: usize = REORDERED / 2;

/// More pictures (and fields, which [`walk`] counts one by one) than any
/// stream shows ahead of one decoded before them: H.264 and HEVC reorder 16
/// frames at most, 32 fields.
pub(crate) const REORDERED: usize = 64;

/// The shortest gap between two of `shown`, which is in the order the
/// pictures are shown. Two pictures at one time are one gap of nothing, not
/// a gap. `None` where there is no gap at all.
pub(crate) fn closest(shown: &[f64]) -> Option<f64> {
    shown
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| g.is_finite() && *g > 0.0)
        .reduce(f64::min)
}

/// `shown`, in order, with no time between an edit and the one before it
/// (`edits`: when each later one begins): what an edit list leaves between two
/// of its edits -- the frame and a bit where they meet, the pause of an empty
/// one -- is not how long the pictures come apart, and one such gap in a clip
/// of three seconds is over the share [`varies`] allows.
fn closed_up<'a>(shown: &'a [f64], edits: &[f64]) -> std::borrow::Cow<'a, [f64]> {
    if edits.is_empty() {
        return shown.into();
    }
    let mut off = 0.0;
    let mut out: Vec<f64> = shown.first().copied().into_iter().collect();
    for w in shown.windows(2) {
        if edits.contains(&w[1]) {
            off += w[1] - w[0];
        }
        out.push(w[1] - off);
    }
    out.into()
}

/// `shown`, in order, of a recording coded in fields, without the pictures
/// that come half a frame after the one before for a field that was lost.
///
/// Where reception loses the first field of a B picture, its second is half a
/// frame from the next picture and reads as that one's pair ([`FieldPairs`]),
/// up to the next reference: one gap of half a frame. A handful of those, in a
/// recorder's 1080i of any length, and [`varies`] said its pictures vary.
/// **Only a gap that stands alone**: pictures that really come twice as fast
/// (a recording of 720p joined on) come so one after another.
fn without_lone_fields(shown: &[f64], fd: f64) -> Vec<f64> {
    let short = |i: usize| i > 0 && shown.get(i).is_some_and(|t| t - shown[i - 1] < 0.75 * fd);
    let lone = |i: usize| short(i) && !short(i - 1) && !short(i + 1);
    (0..shown.len()).filter(|&i| !lone(i)).map(|i| shown[i]).collect()
}

/// How few gaps have to be the wrong size before a stream counts as one
/// whose pictures do not come at a predictable rate, as a share of them all.
///
/// A recording is not disqualified by its faults. Dropouts leave gaps that
/// look exactly like holds -- 28 of them in a 668 MB broadcast recording
/// measured here -- and so does a packet libavcodec would not parse. What
/// tells a variable-rate recording apart from a damaged constant-rate one is
/// that the first does it constantly.
const ODD_GAPS: usize = 1;

/// How many gaps shorter than half a frame it takes to say the pictures come
/// closer together than the recording's own rate. See [`varies`].
const DENSE_GAPS: usize = 4;

/// Too few pictures to be asked. A handful of gaps says nothing either way,
/// and a recording this short is walked again in no time if it matters.
const ENOUGH: usize = 32;

/// Do the pictures come at a rate the frame arithmetic can predict?
///
/// **Not the same question as whether the container declares one.** Every
/// Matroska this was measured on declares a rate; what the pictures do is
/// another matter, and a WebM that has been through `mpdecimate` -- which is
/// what a screen capture and a good deal of what is downloaded amount to --
/// holds a picture for as long as nothing changed, which here was up to 2.4
/// seconds against a declared 29.97.
///
/// A gap is wrong when it is far enough from one frame that no rounding
/// explains it. **2:3 pulldown is deliberately left out of this**: its long
/// gap is exactly one and a half frames, the timeline already counts in
/// fields so that it can hold one, and a recording of film is not a
/// variable-rate recording in the sense this asks about. The bar is set
/// above it.
///
/// The short side is asked as well, for the stream whose declared rate is
/// slower than its own fastest stretch. Nothing measured here has been one,
/// but a container that gets to state one number for a stream that does not
/// have one can state any of them.
fn varies(shown: &[f64], fd: f64) -> bool {
    if fd <= 0.0 || shown.len() < ENOUGH {
        return false;
    }
    // The average can hide repeated holds: 40/40/80 ms averages to
    // 53 ms, below the old 1.75-frame threshold. Use the typical measured
    // gap as well; a 2:3 cadence and millisecond rounding still fit.
    //
    // **Only for the long side.** The short side asks whether a picture
    // comes closer than the grid a constant recording is cut on, and that
    // grid is the average's, so it is asked against the average. Asked
    // against the typical gap it never fires where most gaps are the fast
    // ones: a screen recording remuxed into Matroska (its rate stated as
    // the average) that moves at 30 a second for four seconds and then
    // holds for ten has under 1% of its gaps long, and was called constant
    // at its 10.4 average -- 150 of 195 pictures written.
    let mut gaps: Vec<f64> = shown.windows(2)
        .map(|w| w[1] - w[0]).filter(|g| g.is_finite() && *g > 0.0).collect();
    gaps.sort_by(f64::total_cmp);
    let typical = gaps.get(gaps.len().saturating_sub(1) / 2).copied().map_or(fd, |g| fd.min(g));
    let (mut held, mut dense, mut counted) = (0usize, 0usize, 0usize);
    for w in shown.windows(2) {
        let gap = w[1] - w[0];
        if gap <= 0.0 {
            continue;
        }
        counted += 1;
        // Not `else`: 1.75 of the typical gap can be under half the average.
        if gap > typical * 1.75 {
            held += 1;
        }
        if gap < fd * 0.5 {
            dense += 1;
        }
    }
    if counted < ENOUGH {
        return false;
    }
    // **The two sides are not asked the same question.** A gap too long is
    // what a hold looks like and also what a dropout looks like, so it takes
    // a share of them to tell a recording that varies from one that is
    // damaged. A gap too *short* has no such twin: nothing goes wrong with a
    // recording in a way that puts two of its pictures closer together than
    // its own rate allows, and every one of them is a picture that the
    // output timeline has nowhere to put unless it is divided more finely.
    // So a handful settles it -- enough that one malformed timestamp cannot,
    // and few enough that the ten fast pictures in a twenty-five-minute
    // programme can. Measured across seven broadcast and disc recordings,
    // 47,971 pictures between them: not one gap shorter than half a frame.
    dense >= DENSE_GAPS || held * 100 > counted * ODD_GAPS
}

/// Take the entry points from the index a Blu-ray keeps beside the stream.
///
/// **The pass over the packets, already made and written down.** A disc
/// records where every picture a player may start at is, in `CLIPINF`, and
/// reading that is a hundred kilobytes against the tens of gigabytes the walk
/// reads to arrive at the same list. On the UHD disc measured here, opening a
/// two-and-a-half-hour title went from 8 minutes 45 seconds to under a
/// second.
///
/// Like every index that did not read the pictures, it cannot say whether a
/// GOP is open or whether the leading pictures hanging off one may be thrown
/// away, so `leading_known` is false and [`refine_leading`] measures the
/// handful of points a cut actually uses. What the pictures weigh it cannot
/// say either, and that one is worth a little reading rather than a guess:
/// see [`sample_bit_rate`].
///
/// Falls back to nothing rather than to a guess: a source that is not a clip
/// on a disc, or a disc whose map does not read, returns an error and the
/// caller walks the packets as before.
pub struct DiscIndex;

impl IndexSource for DiscIndex {
    fn name(&self) -> &'static str {
        "disc index"
    }

    fn build(&self, input: IndexInput) -> Result<Index> {
        let IndexInput {
            path,
            video,
            start_time,
            mut ictx,
            ..
        } = input;
        crate::seek_index::opened(path);
        let held = crate::disc::clip_entry_points(path)
            .ok_or_else(|| anyhow!("no entry-point map beside this recording"))?;
        // The map counts on the stream's own clock, the same one the demuxer
        // reports, so a point is rebased exactly as a packet's timestamp is.
        let points: Vec<AccessPoint> = held
            .into_iter()
            .map(|(t, pos)| {
                let t = t - start_time;
                AccessPoint {
                    time: t,
                    lead_start: t,
                    lead_indices: Vec::new(),
                    droppable: true,
                    pos: pos as i64,
                    measured: false,
                }
            })
            .filter(|p| p.time >= -1.0)
            .collect();
        if points.is_empty() {
            return Err(anyhow!(
                "the disc's entry-point map is empty for this recording"
            ));
        }
        // The last picture is not in the map -- the map holds the ones a
        // player may *start* at -- so the container's own length stands
        // wherever it has one, and `end: None` is how that is said.
        //
        // Where it has none, nothing else does either, and a recording of
        // unknown length is one no range can be cut out of: every `--keep`
        // is refused for beginning after the recording ends at zero. The
        // clips on the BD-REs a recorder writes here are that case -- each
        // holds several arrival-time sequences, and libavformat declines to
        // measure a stream whose clock restarts part-way through. The last
        // point in the map, plus the picture it names, is then the best
        // floor there is. It is a floor and not the length: the last picture
        // is still not in the map, so a recording read this way ends up to
        // one interval of entry points short of where it really ends.
        let told = unsafe { (*ictx.as_ptr()).duration != ff::ffi::AV_NOPTS_VALUE };
        let end = (!told)
            .then(|| {
                points
                    .iter()
                    .map(|p| p.time)
                    .fold(f64::NEG_INFINITY, f64::max)
                    .into_finite()
                    .map(|t| t + video.frame_duration())
            })
            .flatten();
        // **Where it has one, the container's length is libavformat's guess
        // off the stream's last timestamps, and it can be a picture short.**
        // On an H.264 clip with a deep B pyramid the last picture shown is
        // not among the last few to arrive, and the guess came out 39.973 s
        // for pictures that run to 40.007 s: a clip joined to another lost
        // its last picture and a frame of its sound at the junction, where
        // the walk over the same clip kept them. So the tail of the clip is
        // read from its last entry point, and the last picture there stands
        // as the end the walk would have given -- only ever making the
        // length longer (see `assemble`). Not asked where the container has
        // no length: the floor above is what those clips (a recorder's,
        // whose clock restarts) have always been planned on.
        let end = match end {
            None if told => tail_end(&mut ictx, video, start_time, &points),
            end => end,
        };
        // What the map cannot say: how much the pictures weigh. Read at a
        // few dozen places rather than guessed at. See [`sample_bit_rate`].
        let bit_rate = sample_bit_rate(&mut ictx, video, &points);
        Ok(Index {
            points,
            leading_known: false,
            pulldown: None,
            variable: None,
            closest: None,
            bit_rate,
            end,
            whole: true,
            sets: None,
        })
    }
}

/// Take the entry points from the container's own seek table.
///
/// MP4 and Matroska both carry one, so this skips the read entirely. It says
/// nothing about leading pictures, hence `leading_known: false`.
///
/// **A container that keeps no table still hands one over.** libavformat
/// indexes what it reads, so a program stream or a transport stream answers
/// with whatever the probe happened to pass on its way to the first few
/// frames -- on a DVD title measured here, eight entries covering the first
/// four seconds of twelve and a half minutes. Nothing in the shape of the
/// answer says which kind it is, and taken at face value that one is worse
/// than no index at all: a cut anywhere past the fourth second finds no
/// entry point to copy from and re-encodes the lot, and `--scenes` pulls
/// every boundary in the recording onto the same picture. So the table is
/// asked the one question that needs nothing read -- does it cover the
/// recording? -- and a table that only covers where the probe went is
/// declined, which sends the caller on to the walk. See [`covers`].
pub struct ContainerIndex;

impl IndexSource for ContainerIndex {
    fn name(&self) -> &'static str {
        "container seek table"
    }

    fn build(&self, input: IndexInput) -> Result<Index> {
        let IndexInput {
            path,
            video,
            start_time,
            mut ictx,
            ..
        } = input;
        crate::seek_index::opened(path);
        // **An MPEG program or transport stream keeps no table at all**, so
        // what libavformat hands over for one is never a table to take --
        // and [`covers`] cannot tell that where the probe read most of a
        // short recording. A program stream's "entries" are wherever a packet
        // carried a decode time: on a nine-second `.mpg` 167 of them, one
        // every other picture, and a cut starting on one stopped with "passed
        // without being met". On the short titles of three DVDs measured
        // here the table began half a second after the first picture and
        // ended at the container's guess of the length, and the whole title
        // came out 15 to 27 pictures short. The walk is a second or two on
        // anything this short, and exact.
        if ictx
            .format()
            .name()
            .split(',')
            .any(|n| matches!(n.trim(), "mpeg" | "mpegts"))
        {
            bail!("an MPEG program or transport stream keeps no seek table");
        }
        // An MP4's public table contains decode times. With B pictures,
        // outline_of cannot use it to classify display gaps. A progressive
        // stream averaging materially below its declared rate may contain
        // repeated holds (40/40/80 ms), so let the caller's packet scan ask
        // its PTS instead. Constant-rate sources retain the fast table path.
        if !video.variable_rate && !video.interlaced() && video.has_b_frames > 0
            && video.base_rate > video.frame_rate * 1.01 && video.base_rate < 1000.0
        {
            bail!(
                "the container's seek table cannot say how long these pictures are shown (B \
                 pictures, averaging below the declared rate); --index scan or auto reads them"
            );
        }
        // How long the recording is, by the container's own reckoning, to ask
        // whether the table below covers it. One that will not say has no
        // table that can be shown to: see [`covers`]. Nor has one whose length
        // is libavformat's guess: see [`length_guessed`].
        let guessed = length_guessed(&ictx);
        let duration = unsafe {
            let d = (*ictx.as_ptr()).duration;
            (d != ff::ffi::AV_NOPTS_VALUE && !guessed)
                .then(|| d as f64 / ff::ffi::AV_TIME_BASE as f64)
                .filter(|d| *d > 0.0)
        };
        // The entries as the table holds them: a timestamp on the stream's
        // own clock and the byte its picture lies at. Kept in that form as
        // well as in seconds because [`table_shift`] asks the stream about
        // them, and what it has to ask with is the number the table gave.
        let mut entries: Vec<(i64, i64)> = Vec::new();
        {
            let stream = ictx
                .stream(video.stream_index)
                .ok_or_else(|| anyhow!("stream {} vanished", video.stream_index))?;
            unsafe {
                let st = stream.as_ptr() as *mut ff::ffi::AVStream;
                let n = ff::ffi::avformat_index_get_entries_count(st);
                for i in 0..n {
                    let e = ff::ffi::avformat_index_get_entry(st, i);
                    if e.is_null() || (*e).flags() & ff::ffi::AVINDEX_KEYFRAME == 0 {
                        continue;
                    }
                    entries.push(((*e).timestamp, (*e).pos));
                }
            }
        }
        if entries.is_empty() {
            return Err(anyhow!("the container has no seek table for this stream"));
        }
        entries.sort_by_key(|&(ts, _)| ts);
        let mut points: Vec<AccessPoint> = entries
            .iter()
            .map(|&(ts, pos)| {
                let t = ts as f64 * video.time_base - start_time;
                AccessPoint {
                    time: t,
                    lead_start: t,
                    lead_indices: Vec::new(),
                    droppable: true,
                    pos,
                    measured: false,
                }
            })
            .collect();
        covers(&points.iter().map(|p| p.time).collect::<Vec<_>>(), duration)?;
        // The table counts on its own clock, and it is not always the one a
        // point is read on. See [`table_shift`], which measures the distance
        // between them at the table's own entries.
        let stamps: Vec<i64> = entries.iter().map(|&(ts, _)| ts).collect();
        let (head, rest, unnamed) = table_shift(&mut ictx, video, &stamps)?;
        if unnamed {
            points.remove(0);
        }
        // **The head of an `.avi` timed on asking, where the copy reads it**:
        // from the open, which is not sought (see `seek_to` in
        // [`crate::cut`]). libavformat stamps such a file's first key picture
        // itself there, and after a seek leaves it to be timed with the rest:
        // an MPEG-1 `.avi` with B pictures read 0.000 s from the open and
        // 0.040 s back from the seek this table is measured by, and every
        // range kept from the head was refused, "the entry point at 0.040s
        // was passed without being met". Taken from the open, the head is
        // where the walk ([`PacketScan`]) puts it. The first picture has nothing
        // decoded before it, so nothing leads it.
        let opened = crate::input::avi_untimed(&ictx)
            .then(|| head_from_the_open(path, video))
            .flatten()
            .map(|t| t - start_time)
            .filter(|t| points.first().is_some_and(|p| (p.time + head - t).abs() <= 2.0 * video.frame_duration()));
        for (i, slot) in points.iter_mut().enumerate() {
            slot.time += if i == 0 { head } else { rest };
            if let Some(t) = opened.filter(|_| i == 0) {
                // Measured already, and not again from a seek
                // ([`refine_leading`]), which would put it back.
                slot.time = t;
                slot.measured = true;
            }
            slot.lead_start = slot.time;
        }
        Ok(Index {
            points,
            leading_known: false,
            pulldown: None,
            variable: None,
            closest: None,
            bit_rate: None,
            end: None,
            whole: true,
            sets: None,
        })
    }
}

/// The time the first key picture of `video` is read at by a demuxer just
/// opened on `path`, read on from the open as a copy of the head reads it.
fn head_from_the_open(path: &str, video: &VideoInfo) -> Option<f64> {
    let mut ictx = crate::input::demux(path).ok()?;
    let found = ictx
        .read_packets()
        .take(4096)
        .find(|(s, p)| s.index() == video.stream_index && p.is_key())
        .and_then(|(_, p)| p.pts())
        .map(|pts| pts as f64 * video.time_base);
    found
}

/// How many of a seek table's entries are read back to measure the distance
/// between its clock and the pictures'.
const SHIFT_SAMPLES: usize = 8;

/// How far a seek table's clock stands from the clock a point is read on,
/// measured at the table's own entries. Comes back as the shift the first
/// entry wants and the shift the rest want, and whether the table's first
/// entry names no picture and is to be left out (then the first shift is
/// the second entry's).
///
/// **A table is indexed in decode order and a point is read as the instant
/// its picture is shown.** MP4 keeps its entries in the sample table, whose
/// timestamps are decode times, and libavformat hands one over as it stands;
/// Matroska counts its cues in presentation time and wants nothing done to
/// them. Nothing in the shape of the answer says which kind it is, so it is
/// asked: seek to an entry, and read what the picture it lands on says its
/// own time is.
///
/// Where the stream reorders nothing the two clocks are the same and this
/// comes back nought. Where it carries B pictures they stand the reorder
/// delay apart -- two frames, 0.083 s, on the 23.976 fps H.264 MP4 measured
/// here -- and every entry point came out that much early. What that costs is
/// not a frame's worth of anything: an instant two frames before an entry
/// point is not an entry point, so the film strip's cells stopped standing on
/// held pictures and were decoded out of the recording from the GOP before,
/// one GOP of decoding apiece. On material whose GOPs run four seconds and
/// longer -- which is what a file off the web is -- that is what a refresh
/// cost, and the strip stood still while the playhead went on.
///
/// **The first entry is measured on its own**, because the first picture is
/// not like the others: nothing is decoded before it, so it waits only as
/// long as the codec's own delay where the rest wait for their leading
/// pictures too. On the open-GOP fixture the head stands two frames from its
/// entry and every other picture five, and a single shift put one or the
/// other five frames out.
///
/// Measured rather than worked out from the reorder depth the container
/// declares, and measured at several places rather than at one: the question
/// is what *this* table's timestamps mean, and a table that gives no one
/// answer to it -- a delay that changes part way through, entries that land
/// on pictures they do not name -- is one nothing here can mend. It is
/// declined, and the caller walks the packets as it does for any other table
/// that cannot be shown to be describing the recording.
///
/// What is left over is material whose pictures do not come at one rate. What
/// a picture waits is a whole number of pictures and what this measures is
/// seconds, so where the durations vary the two part company by a fraction of
/// a frame here and there. On a variable-rate recording of 1467 entry points
/// measured here, four of them end up more than half a frame from their
/// picture -- against all 1467 of them before. Those four cost the film strip
/// a decode apiece, and a cut near one is put back onto its picture by
/// [`refine_leading`] like any other.
pub fn table_shift(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    stamps: &[i64],
) -> Result<(f64, f64, bool)> {
    let half = video.frame_duration() / 2.0;
    let at = |ts: i64| ts as f64 * video.time_base;
    // Which entry stands nearest an instant, which is how a picture is
    // matched back to the entry that names it.
    let nearest = |t: f64| {
        let i = stamps.partition_point(|&ts| at(ts) < t);
        [i.wrapping_sub(1), i]
            .iter()
            .filter_map(|&j| stamps.get(j).map(|&ts| (j, at(ts))))
            .min_by(|a, b| (a.1 - t).abs().total_cmp(&(b.1 - t).abs()))
    };
    let take = SHIFT_SAMPLES.min(stamps.len());
    let mut head: Option<f64> = None;
    let mut body: Vec<f64> = Vec::new();
    // Whether the first entry names no picture: see the end of this.
    let mut unnamed = false;
    for k in 0..take {
        let stamp = stamps[k * stamps.len() / take];
        unsafe {
            let sought = ff::ffi::av_seek_frame(
                ictx.as_mut_ptr(),
                video.stream_index as i32,
                stamp,
                ff::ffi::AVSEEK_FLAG_BACKWARD,
            );
            if sought < 0 {
                continue;
            }
        }
        // Whichever key picture the seek landed on, which is not always the
        // one asked for: libavformat's search through the table stops at the
        // first entry it finds below the one wanted, so a seek to an entry
        // can land an entry or two early. It does not matter which -- what is
        // being measured is the distance between the clocks, and any entry
        // and its own picture measure it. Which entry it was is read back
        // below, because the first one is measured apart from the rest.
        //
        // A ceiling on the read, for a stream that hands back no key picture
        // at all after the seek: the landing is one, so this is reached only
        // where something is wrong.
        let mut landed = None;
        for (s, p) in ictx.read_packets().take(4096) {
            if s.index() != video.stream_index || !p.is_key() {
                continue;
            }
            landed = p.pts().map(|t| (at(t), p.dts().map_or(at(t), &at)));
            break;
        }
        let Some((shown, decoded)) = landed else {
            bail!("the container's seek table lands where the stream has no key picture");
        };
        // Which entry names this picture, and on which clock. A table counted
        // in decode order has an entry standing on the picture's decode time
        // and the shift is what the picture waits; one counted in
        // presentation order has an entry standing on the picture's own time
        // and there is nothing to shift. An entry near neither is not
        // describing this stream's pictures at all -- measured here on an
        // MPEG-2 stream in an MP4, three of whose five entries stand two
        // frames from any picture in the file -- and a shift taken off it
        // would be the distance to the entry before.
        let found = nearest(decoded)
            .filter(|(_, e)| (e - decoded).abs() <= half)
            .map(|(i, e)| (i, shown - e))
            .or_else(|| {
                nearest(shown)
                    .filter(|(_, e)| (e - shown).abs() <= half)
                    .map(|(i, _)| (i, 0.0))
            });
        let Some((i, shift)) = found else {
            bail!(
                "the container's seek table has no entry on the picture at {shown:.3}s -- it is \
                 not a table of this stream's entry points"
            );
        };
        // **A first entry that a seek to lands on the second's picture names
        // none.** libavformat indexes an FLV's key tags as it reads them,
        // and the first is the AVC configuration, a tag of no picture
        // stamped 0 ahead of the first one. Where the file also carries
        // the keyframes of its metadata the table covers the recording and
        // is taken, and that entry became an entry point 0.066 s before the
        // first picture (the second entry's shift put on a stamp of 0),
        // which no copy of the head could find: a cut keeping the head was
        // refused. It is left out, and the entry after it is measured as
        // the first, which it is.
        if k == 0 && i == 1 {
            unnamed = true;
        }
        let first = usize::from(unnamed);
        if i == first {
            head = Some(shift);
        } else if i > first {
            body.push(shift);
        }
    }
    if body.is_empty() {
        bail!("the container's seek table was read back at no entry but its first");
    }
    let lo = body.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = body.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    // Half a frame, which is the width of the question being asked: the two
    // clocks are a whole number of pictures apart or they are not one answer.
    if hi - lo > half {
        bail!(
            "the container's seek table stands between {lo:.3}s and {hi:.3}s from the pictures \
             it names -- it is not counting on one clock"
        );
    }
    let rest = crate::thumbs::median_gap(&body).unwrap_or(0.0);
    Ok((head.unwrap_or(rest), rest, unnamed))
}

/// Does a seek table cover the recording, or only the part a probe read?
///
/// There are two ways to fall short of covering it, and a program stream
/// shows both. The plain one is stopping early: the table runs out where the
/// probe stopped and the rest of the recording has no entry point in it. The
/// other is a hole, and it is the one that gets through a test written only
/// against the end -- libavformat measures a program stream's length by
/// seeking to the far end and reading what is there, and indexes that packet
/// like any other. The table it leaves behind on a DVD title measured here is
/// ten entries over the first five seconds and one entry at 5110.6s of
/// 5110.9s. It reaches the end. It holds nothing in between, and the film
/// strip drawn from it has two cells in an hour and a half.
///
/// So both are asked, each against the figure that can answer it. The end is
/// asked against the table's own spacing, taken as the median gap, because a
/// real table's last entry is an entry or two short of the end whatever it is
/// spaced at. The hole is asked against the recording's length instead: gaps
/// in a real table vary by more than a factor of three -- an encoder puts an
/// entry wherever the picture changes -- and what is being caught here is not
/// an uneven table but an empty one, so the bar is set where no table a
/// container kept can reach it and a probe's cannot help but.
///
/// The floors are for the short recording, whose entry points sit in the
/// first seconds because that is where the recording is.
///
/// **Where the container states no length, no table is taken.** A Matroska
/// or WebM written live -- a browser's recorder, a streaming muxer -- has
/// neither a `Duration` nor cues, and where its sound begins more than a GOP
/// after its pictures the probe reads on past two or three key pictures
/// looking for it. Those passed for a table, evenly spaced and with no end to
/// be short of, and nothing else said how long the recording was: it opened
/// as 0 s long, and joined to another it was left out whole without a word.
/// The walk finds the entry points and the length both.
fn covers(times: &[f64], duration: Option<f64>) -> Result<()> {
    let (Some(&first), Some(&last)) = (times.first(), times.last()) else {
        return Ok(());
    };
    let Some(duration) = duration else {
        bail!(
            "the container does not say how long the recording is, so its seek table ({first:.1}s \
             to {last:.1}s) cannot be shown to cover it"
        );
    };
    let gaps: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let widest = gaps.iter().copied().fold(0.0, f64::max);
    let allowed = (duration / 10.0).max(30.0);
    if widest > allowed {
        bail!(
            "the container's seek table leaves {widest:.1}s with no entry point in it -- it is \
             what the probe read, not a table the container kept"
        );
    }
    // **A table of one entry is not a table.** It has no spacing to be
    // measured by, so the widest gap above is nought and passes, and the
    // end's question below is asked against a floor of ten seconds -- so
    // every recording shorter than that, and every short one whose probe
    // stopped after the first picture, was taken at its word. Measured on an
    // eight-second WebM whose pictures carry eight entry points: the table
    // offered one, at nought, and the cut re-encoded the whole range rather
    // than copying five seconds of it. Nothing is lost by declining, because
    // what a decline asks for is the walk, and a recording with genuinely
    // one entry point is one GOP long and walked in no time at all.
    if times.len() < 2 {
        bail!(
            "the container's seek table has one entry and cannot be shown to cover the \
             recording -- it is what the probe read, not a table the container kept"
        );
    }
    // **The end's floor is ten seconds, or half the recording where that is
    // less.** Ten alone let every recording shorter than about that through
    // on whatever the probe read: a six-second Matroska whose cues are not
    // read at open (libavformat reads them only on a seek) offered the two
    // entries the probe passed, at 0 and 0.4 s, and every cut of it after
    // the first half second was re-encoded to its end where four GOPs could
    // have been copied. Declining costs the walk, which on anything this
    // short is nothing.
    let spacing = crate::thumbs::median_gap(&gaps).unwrap_or(0.0);
    if duration - last > (spacing * 3.0).max(10.0_f64.min(duration / 2.0)) {
        bail!(
            "the container's seek table stops at {last:.1}s of {duration:.1}s -- it is \
             what the probe read, not a table the container kept"
        );
    }
    Ok(())
}

/// Which of the fields a recording is coded in, one to a packet, are the
/// second of their frame: counted in twos, in the order they are decoded.
///
/// **And set right where the count is out.** Reception that loses one field
/// of a frame leaves its other alone, and by the count alone every pair after
/// it is made of two frames' halves: the recording's last picture was taken to
/// begin on its second field, and its length read half a frame long. Two
/// fields that are not half a frame apart are no pair -- or are one of which a
/// time is damaged -- and the field after them says which: half a frame from
/// the second, it is that one's other half. A recording with every field in
/// its place is never asked.
#[derive(Default)]
struct FieldPairs {
    /// The field waiting for its other half, by its time if it has one.
    open: Option<Option<f64>>,
    /// The time of the last one called a second, not half a frame from its
    /// first.
    doubted: Option<f64>,
}

impl FieldPairs {
    /// Takes the next picture, coded as a field or not, shown at `at` where it
    /// states a time. Whether it is a second field, and the time of the one
    /// before it where that turns out to have been a first.
    fn step(&mut self, field: bool, at: Option<f64>, fd: f64) -> (bool, Option<f64>) {
        // No recording codes more than thirty frames a second as fields, and
        // one stating sixty counts those.
        let near = |a: f64, b: f64| (a - b).abs() < 0.75 * fd.max(1.0 / 31.0);
        let was_first = self.doubted.take().filter(|&d| field && at.is_none_or(|t| near(d, t)));
        if was_first.is_some() {
            self.open = None;
            return (true, was_first);
        }
        let first = self.open.take();
        let second = field && first.is_some();
        if second {
            // Seconds apart, one of the two is damage: they were a pair.
            self.doubted =
                at.filter(|&t| first.flatten().is_some_and(|f| !near(f, t) && !far_from(t, f)));
        } else if field {
            self.open = Some(at);
        }
        (second, None)
    }
}

/// How far past a clip's last entry point [`tail_end`] reads before giving
/// up: several seconds of the fastest disc stream, where the last GOP is a
/// second or two.
const TAIL_LIMIT: u64 = 96 << 20;

/// Where the pictures of a clip on a disc end: the last one shown after its
/// last entry point, plus its frame, as [`walk`] has it -- the second field
/// of a pair is the first's other half, not a picture of its own. Read from
/// that entry point's byte to the end of the clip. `None` where the read
/// does not get there whole: a seek that fails, an error, a tail longer than
/// [`TAIL_LIMIT`].
fn tail_end(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    points: &[AccessPoint],
) -> Option<f64> {
    let last = points.iter().filter(|p| p.pos >= 0).max_by_key(|p| p.pos)?;
    let from = last.pos as u64;
    if !seek_byte(ictx, from as i64) {
        return None;
    }
    let codec = video.codec.as_str();
    let framing = video.framing;
    let mut shape = video.field_shape;
    let mut pairs = FieldPairs::default();
    let mut opened = false;
    let mut shown = f64::NEG_INFINITY;
    let mut reading = ictx.read_packets();
    for (s, p) in reading.by_ref() {
        if p.position() >= 0 && (p.position() as u64) < from {
            continue;
        }
        if p.position() >= 0 && p.position() as u64 - from > TAIL_LIMIT {
            return None;
        }
        if s.index() != video.stream_index {
            continue;
        }
        // From the entry point's own picture, which is where a pair of
        // fields can be counted from.
        if !opened {
            if !p.is_key() {
                continue;
            }
            opened = true;
        }
        let second_half = video.field_shape.is_some() && {
            if let Some(restated) =
                p.data().and_then(|d| bitstream::restated_field_shape(codec, d, framing))
            {
                shape = restated;
            }
            let field = p
                .data()
                .is_some_and(|d| bitstream::is_field_picture(d, codec, framing, shape.as_ref()));
            let at = p.pts().map(|pts| pts as f64 * video.time_base - start_time);
            let (second, was_first) = pairs.step(field, at, video.frame_duration());
            shown = was_first.map_or(shown, |t| shown.max(t));
            second
        };
        if second_half {
            continue;
        }
        if let Some(pts) = p.pts() {
            shown = shown.max(pts as f64 * video.time_base - start_time);
        }
    }
    if reading.finished().is_err() {
        return None;
    }
    shown.into_finite().map(|t| t + video.frame_duration())
}

/// `f64::max` over an empty run gives negative infinity, which is not an
/// answer about where a recording ends.
trait Finite {
    fn into_finite(self) -> Option<f64>;
}

impl Finite for f64 {
    fn into_finite(self) -> Option<f64> {
        self.is_finite().then_some(self)
    }
}

/// Is an environment switch turned off?
pub(crate) fn off(key: &str) -> bool {
    matches!(
        std::env::var(key).as_deref(),
        Ok("0") | Ok("off") | Ok("no")
    )
}

/// How far a program stream's pictures may go back before their clock is
/// called one that starts again. See [`clock_restart`].
///
/// A quarter of a second: half the shortest GOP a program stream is made
/// with, so that two recordings whose clocks overlap by less than a GOP are
/// still caught, and many times what an entry point's time can be out by
/// where libavformat had to work it out from the pictures around it (a
/// frame or two). It was a second, and two `.mpg` joined end to end whose
/// clocks overlapped by half of one slipped past: their pictures in the
/// overlap were read interleaved, and a cut of the whole left 11 of them and
/// 21 frames of the sound out as "damage". A DVD title's rows are split by
/// the same step back (`runs_of` in [`crate::dvd`]).
pub(crate) const RESTART: f64 = 0.25;

/// Where a program stream's clock starts again, if it does: the byte of the
/// first entry point that comes back, its time, and the latest time before it.
///
/// **Two recordings one after another in one file** -- two `.mpg` joined with
/// `cat` or `copy /b`, the `.VOB` files of a DVD set holding more than one
/// title, a DVD recorder's `.VRO` -- each with a clock of its own from near
/// nought. A program stream has nothing to say where one ends, and read as
/// one recording its entry points sorted by time were the two interleaved: a
/// cut of the whole kept half the pictures with only a note about the sound,
/// and a cut from 2 to 4 s wrote the first recording's pictures while the
/// preview showed the second's. A transport stream's clock that starts again
/// is a recorder's seam and has its own answer ([`crate::restamp`]); this is
/// asked of program streams only.
///
/// **In the order the bytes come**, against the latest time so far and not
/// against the entry point before: the entry points are pictures a GOP apart,
/// which only go back at such a seam. Within one recording they never go
/// back at all -- on every DVD title measured here, not once -- and what
/// does go back is not an entry point: B pictures shown before the anchor
/// before them. The 33-bit clock's wrap is unwrapped by libavformat. A
/// clock that steps back by less than a GOP (a stream paused and picked up
/// a little earlier) is the same overlap in small, and reads the same way:
/// the pictures in it interleave. A DVD title as this program reads it off a
/// disc is cut into rows where its clock leaves off (`dvd::runs_of`), so a
/// row holds none. Points whose byte is unknown (-1) say nothing.
///
/// **A restart can also come out as a leap forward.** When the first picture
/// is more than a minute into its clock, libavformat takes a later clock near
/// nought for a wrap and adds 2^33 to it, so the second recording reads half a
/// day *ahead* (a DVD's last `.VOB` opened alone: 2807 s, then 95443 s). No
/// recording leaps by half the 33-bit clock; a step forward that large is the
/// same restart.
pub(crate) fn clock_restart(points: &[AccessPoint]) -> Option<(i64, f64, f64)> {
    const LEAP: f64 = (1u64 << 32) as f64 / 90_000.0;
    let mut by_byte: Vec<&AccessPoint> = points.iter().filter(|p| p.pos >= 0).collect();
    by_byte.sort_by_key(|p| p.pos);
    let mut latest = f64::NEG_INFINITY;
    for p in by_byte {
        if p.time < latest - RESTART || (latest.is_finite() && p.time > latest + LEAP) {
            return Some((p.pos, p.time, latest));
        }
        latest = latest.max(p.time);
    }
    None
}

/// The access point decoding has to begin at to produce the picture at `time`.
pub fn entry_before(points: &[AccessPoint], time: f64, slack: f64) -> Option<&AccessPoint> {
    points.iter().rev().find(|p| p.time <= time + slack)
}

/// Put the demuxer on the access point that can decode `time`, by byte
/// offset. Answers the access point's presentation time, or nothing if the
/// caller has to fall back to a timestamp seek.
///
/// This is the whole point of holding an index rather than asking the
/// container. A transport stream carries no seek table, so libavformat
/// answers a timestamp by bisecting the file, and the landing is only
/// approximate: it can arrive past the entry point wanted, or inside a GOP
/// whose sequence header has already gone by. The only fix available without
/// an index is to aim `seek_margin` seconds early and read forward, which
/// costs a few GOPs of decoding on every move of the pointer -- and still
/// fails, sometimes, when one margin is not enough.
///
/// The index has the byte the access point's packet begins at, so there is
/// nothing to approximate: seek there and the next packet out of the demuxer
/// is the one wanted.
pub fn seek_to_entry(
    ictx: &mut ff::format::context::Input,
    src: &Source,
    time: f64,
) -> Option<f64> {
    if !src.byte_seekable || off("SMARTCUT_BYTE_SEEK") {
        return None;
    }
    let entry = entry_before(&src.points, time, 1e-6)?;
    if entry.pos < 0 {
        return None;
    }
    seek_byte(ictx, entry.pos).then_some(entry.time)
}

/// Put the demuxer at byte `pos`, where a packet begins. False where it
/// would not go.
///
/// **On packets of 192 bytes, past the arrival stamp in front where that
/// holds a 0x47, or the four bytes before it do.** A `.m2ts` packet's place is
/// its stamp's, and from four bytes ahead of there libavformat looks for the
/// next 0x47, the byte a packet opens on. Among those eight stands one at
/// about one packet in 40, and the read then went on from the wrong place,
/// without the packet sought. That was the key picture of
/// one entry point in 49 of a 4K broadcast: a still in its GOP was grey, and
/// `--verify` of a right cut opening there said "26 frame(s) do not match".
/// Four bytes on is the packet itself, and its place is stated as before.
///
/// **Packets of 204 bytes likewise**, which end on sixteen of error
/// correction: libavformat states a packet's place sixteen ahead of it, and
/// looks from sixteen ahead of that. One packet in eight has a 0x47 there.
/// Asked only of a stream libavformat itself reads in packets of 204: two
/// bytes of a damaged or a last packet of 188 are no sign of one.
pub(crate) fn seek_byte(ictx: &mut ff::format::context::Input, pos: i64) -> bool {
    // Stream index -1 with AVSEEK_FLAG_BYTE means "the timestamp is a byte
    // offset": libavformat repositions the file and flushes what it had
    // buffered, and the demuxer picks the stream up again from there.
    if unsafe { ff::ffi::av_seek_frame(ictx.as_mut_ptr(), -1, pos, ff::ffi::AVSEEK_FLAG_BYTE) } < 0 {
        return false;
    }
    past_stamp(ictx)
}

/// [`seek_byte`]'s step over the arrival stamp, from wherever the last seek
/// put the demuxer. A seek to the head goes by the clock and lands on the
/// first picture's stamp all the same, and lost that picture where the stamp
/// held a 0x47.
pub(crate) fn past_stamp(ictx: &mut ff::format::context::Input) -> bool {
    if ictx.format().name() != "mpegts" {
        return true;
    }
    let mut head = [0u8; 3 * 204 + 17];
    // SAFETY: the context is open, and `head` holds what is asked for. What
    // is read here is read again out of the reader's own buffer.
    unsafe {
        let pb = (*ictx.as_mut_ptr()).pb;
        if pb.is_null() {
            return true;
        }
        let pos = ff::ffi::avio_seek(pb, 0, 1);
        if pos < 0 {
            return true;
        }
        let got = ff::ffi::avio_read(pb, head.as_mut_ptr(), head.len() as i32).max(0) as usize;
        let mut past = 0;
        let mut size = 0i64;
        let asked = ff::ffi::av_opt_get_int(
            (*ictx.as_mut_ptr()).priv_data,
            c"ts_packetsize".as_ptr(),
            0,
            &mut size,
        );
        if let Some(ahead) = ahead_of_a_packet(&head[..got], asked >= 0 && size == 204) {
            // The end of the packet before, which that search goes back to
            // (`mpegts_resync`: by a packet of 192 from 188 on).
            let mut before = [0u8; 16];
            let hides = head[..ahead].contains(&0x47)
                // Its one other rule: from a 0x80 it goes to a 0x47 twelve
                // bytes on without looking. Stamps of a recording that may be
                // copied once begin so for 0.6 s in every 40.
                || (head[0] == 0x80 && head.get(12) == Some(&0x47))
                || (pos >= ahead as i64
                    && ff::ffi::avio_seek(pb, pos - ahead as i64, 0) >= 0
                    && ff::ffi::avio_read(pb, before.as_mut_ptr(), ahead as i32) == ahead as i32
                    && before[..ahead].contains(&0x47));
            past = if hides { ahead as i64 } else { 0 };
        }
        ff::ffi::avio_seek(pb, pos + past, 0) >= 0
    }
}

/// How many bytes ahead of a packet these stand: the four of a 192-byte
/// packet's arrival stamp, the sixteen libavformat places a 204-byte one
/// early by. `None` on a packet itself, and where neither. `corrected` is
/// whether the stream is one of 204. See [`seek_byte`].
fn ahead_of_a_packet(head: &[u8], corrected: bool) -> Option<usize> {
    let runs = |from: usize, step: usize| {
        head.len() > from && head[from..].iter().step_by(step).all(|&b| b == 0x47)
    };
    if runs(0, 188) || (corrected && runs(0, 204)) {
        None
    } else if runs(4, 192) {
        Some(4)
    } else {
        (corrected && runs(16, 204)).then_some(16)
    }
}

#[cfg(test)]
mod stamp_tests {
    use super::ahead_of_a_packet;
    use crate::input::ReadPackets;

    #[test]
    fn an_arrival_stamp_is_told_from_a_packet() {
        let packets = |stamp: Option<[u8; 4]>| {
            let mut all = Vec::new();
            for k in 0..4u8 {
                match stamp {
                    Some(s) if k == 0 => all.extend(s),
                    Some(_) => all.extend([0x10, k, 0, 0]),
                    None => {}
                }
                all.push(0x47);
                all.extend([k; 187]);
            }
            all.truncate(3 * 192 + 5);
            all
        };
        assert_eq!(ahead_of_a_packet(&packets(Some([0x10, 0x47, 0x04, 0xca])), false), Some(4));
        assert_eq!(ahead_of_a_packet(&packets(Some([0x47, 0x47, 0x04, 0x47])), false), Some(4));
        assert_eq!(ahead_of_a_packet(&packets(Some([0x0f, 0x6b, 0x11, 0x94])), false), Some(4));
        // Packets of 188 bytes, a 0x47 in the first one's header or not.
        assert_eq!(ahead_of_a_packet(&packets(None), false), None);
        let mut plain = packets(None);
        plain[4] = 0x47;
        plain[196] = 0x47;
        plain[388] = 0x47;
        plain[580] = 0x47;
        assert_eq!(ahead_of_a_packet(&plain, false), None);
        // The file's last packet, and less than one.
        assert_eq!(ahead_of_a_packet(&packets(Some([0x47, 0, 0, 0]))[..192], false), Some(4));
        assert_eq!(ahead_of_a_packet(&[0x47, 0, 0, 0], false), None);
        assert_eq!(ahead_of_a_packet(&[], false), None);
        // Packets of 204 bytes, from the correction of the one before and
        // from the packet itself.
        let mut long = Vec::new();
        for k in 0..4u8 {
            long.push(0x10);
            long.extend([0x47; 16]);
            long.extend([k; 187]);
        }
        assert_eq!(ahead_of_a_packet(&long[..3 * 204 + 17], true), Some(16));
        assert_eq!(ahead_of_a_packet(&long[..3 * 204 + 17], false), None);
        long.drain(..16);
        assert_eq!(ahead_of_a_packet(&long[..3 * 204 + 17], true), None);
        // The last packet of a 188-byte recording, a few bytes behind it.
        let mut last = vec![0x47; 188];
        last.extend([0; 9]);
        last[4] = 0;
        assert_eq!(ahead_of_a_packet(&last, false), None);
    }

    /// A 0x47 in any of the eight bytes ahead of a packet, and the packet is
    /// still the first one read after the seek to it: in the middle of a
    /// stream and at its last packet.
    #[test]
    fn a_packet_is_met_whatever_stands_ahead_of_it() {
        fn section(pid: u8, mut body: Vec<u8>) -> Vec<u8> {
            let crc = crate::si::crc32(&body);
            body.extend(crc.to_be_bytes());
            let mut p = vec![0x47, 0x40, pid, 0x10, 0];
            p.extend(body);
            p.resize(188, 0xFF);
            p
        }
        // One programme (map on 0x20, its one stream of private data on
        // 0x101), then a null packet and a unit of one packet by turns.
        let mut packets = vec![
            section(0, vec![0, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xE0, 0x20]),
            section(0x20, vec![2, 0xB0, 18, 0, 1, 0xC1, 0, 0, 0xE1, 0x01, 0xF0, 0, 6, 0xE1, 0x01, 0xF0, 0]),
        ];
        const UNITS: u8 = 60;
        for k in 0..UNITS {
            packets.push([&[0x47, 0x1F, 0xFF, 0x10][..], &[0xFF; 184]].concat());
            let pts = 90_000 + 3_000 * u64::from(k);
            let mut p = vec![0x47, 0x41, 0x01, 0x10 | (k & 15), 0, 0, 1, 0xBD, 0, 178, 0x80, 0x80, 5];
            p.extend([
                0x21 | (pts >> 29) as u8 & 0x0E,
                (pts >> 22) as u8,
                (pts >> 14) as u8 | 1,
                (pts >> 7) as u8,
                (pts << 1) as u8 | 1,
            ]);
            p.resize(188, k);
            packets.push(p);
        }
        let at = std::env::temp_dir().join(format!("stamps-{}.m2ts", std::process::id()));
        let met = |bytes: &[u8], pos: usize| {
            std::fs::write(&at, bytes).unwrap();
            let mut ictx = crate::input::demux(&at.to_string_lossy()).unwrap();
            assert!(super::seek_byte(&mut ictx, pos as i64));
            let first = ictx.read_packets().next();
            first.map(|(_, p)| (p.position(), p.data().map(|d| d[0])))
        };
        let stamped: Vec<u8> = packets.iter().flat_map(|p| [&[0x10, 0, 0, 0][..], p].concat()).collect();
        // Sixteen bytes behind each packet, and its place that far ahead.
        let corrected: Vec<u8> = packets.iter().flat_map(|p| [p, &[0x10; 16][..]].concat()).collect();
        for unit in [20, UNITS - 1] {
            let n = 2 + 2 * usize::from(unit) + 1;
            for (clean, pos, sync) in
                [(&stamped, n * 192, n * 192 + 4), (&corrected, n * 204 - 16, n * 204)]
            {
                let want = Some((pos as isize, Some(unit)));
                for ahead in 0..=2 * (sync - pos) {
                    let mut bytes = clean.clone();
                    if ahead > 0 {
                        bytes[sync - ahead] = 0x47;
                    }
                    assert_eq!(met(&bytes, pos), want, "a 0x47 {ahead} byte(s) ahead of {sync}");
                }
            }
            // A stamp from 0x80 on, and a 0x47 twelve bytes after that.
            let mut bytes = stamped.clone();
            bytes[n * 192] = 0x80;
            bytes[n * 192 + 12] = 0x47;
            assert_eq!(met(&bytes, n * 192), Some(((n * 192) as isize, Some(unit))), "a stamp from 0x80 on");
        }
        let _ = std::fs::remove_file(&at);
    }
}

// --- shared machinery ---------------------------------------------------

struct PacketView {
    pts: f64,
    /// Decode timestamp. A container's seek table is indexed by this, not by
    /// presentation time, and on a B-pyramid the gap between the two is not
    /// even constant -- so an entry has to be matched on DTS and read back as
    /// PTS.
    dts: f64,
    /// Whether `dts` is the packet's own, not its shown time put in where
    /// the demuxer gave none -- a Matroska's first pictures, before
    /// libavformat has worked out how far the stream reorders. See
    /// [`strays`], which asks a decode time only where it is the packet's.
    dts_stated: bool,
    key: bool,
    reference: bool,
    /// Byte offset the packet starts at, or -1 where the demuxer does not say.
    pos: i64,
    /// On an entry point: whether nothing but its own leading pictures is
    /// predicted from those of them that are reference pictures, as
    /// [`crate::leadrefs`] followed the stream. `None` where that was not
    /// asked or could not be answered.
    unreferenced: Option<bool>,
    /// Whether an MP4's edit list has it decoded and not shown.
    hidden: bool,
}

/// The access point rooted at `i`, from the packets that follow it.
///
/// `always_droppable` is the codec answering for its leading pictures where
/// it can, rather than each picture answering for itself; see
/// [`bitstream::leading_always_droppable`].
///
/// **A leading picture that is a reference is droppable all the same where
/// only other leading pictures predict from it** -- the second B of a pair
/// that predicts from the first. Whether anything else does is what
/// [`crate::leadrefs`] followed the stream to find (`unreferenced`); where it
/// could not say, the flag stands as it always has.
fn point_at(packets: &[PacketView], i: usize, always_droppable: bool) -> AccessPoint {
    let pkt = &packets[i];
    let mut lead_start = pkt.pts;
    let mut lead_indices = Vec::new();
    let mut referenced = false;
    for (j, next) in packets[i + 1..].iter().enumerate() {
        if next.key {
            break;
        }
        if next.pts < pkt.pts {
            lead_start = lead_start.min(next.pts);
            lead_indices.push(j + 1);
            referenced |= next.reference;
        }
    }
    let droppable = always_droppable || !referenced || pkt.unreferenced == Some(true);
    AccessPoint {
        time: pkt.pts,
        lead_start,
        lead_indices,
        droppable,
        pos: pkt.pos,
        measured: true,
    }
}

/// Derive access points from a run of packets in decode order.
fn points_from(packets: &[PacketView], codec: &str) -> Vec<AccessPoint> {
    let always_droppable = bitstream::leading_always_droppable(codec);
    let mut points: Vec<AccessPoint> = (0..packets.len())
        .filter(|&i| packets[i].key)
        .map(|i| point_at(packets, i, always_droppable))
        .collect();
    points.sort_by(|a, b| {
        a.time
            .partial_cmp(&b.time)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    points
}

/// Which of the packets of `window` is the key picture an index put at `time`
/// and at byte `pos`, by the byte.
///
/// **An MP4 of two edits can hand one key picture over twice**, shown in the
/// one and hidden in the other, at one byte. The first of them was taken: an
/// entry point at 2.002 s moved to the hidden copy's 0.759, the copy ended
/// there, and a picture was written twice. So never one that is hidden, whose
/// entry points are taken away before ([`crate::EditKeys::take_hidden`]), and
/// of several the one nearest to `time`; but one alone however far off, since
/// behind a long hold the table's time is out by the hold. Two within a frame
/// are the fields of one picture, and the first is meant.
fn at_its_byte(window: &[PacketView], pos: i64, time: f64, fd: f64) -> Option<usize> {
    let off = |i: usize| (window[i].pts - time).abs();
    (0..window.len())
        .filter(|&i| pos >= 0 && window[i].key && window[i].pos == pos && !window[i].hidden)
        .reduce(|best, i| if off(i) + fd < off(best) { i } else { best })
}

/// The key picture of `window` shown nearest to `time`, where `i` is the one
/// found and is itself shown within `half` a frame of it; `i` unless another
/// is nearer by more than a millisecond. One found by its decode time or its
/// byte, shown further off, is the one meant and stands.
///
/// Half a frame of the average holds two of them in a recording of key
/// pictures alone that mostly stands still (13 a second on the average, 30
/// where it moves), and the first was taken: the entry point moved onto the
/// picture before it and its own was gone from the list.
fn nearest_key(window: &[PacketView], i: usize, time: f64, half: f64) -> usize {
    let off = |i: usize| (window[i].pts - time).abs();
    if off(i) >= half {
        return i;
    }
    (i + 1..window.len())
        .filter(|&k| window[k].key && window[k].hidden == window[i].hidden)
        .fold(i, |best, k| if off(k) + 1e-3 < off(best) { k } else { best })
}

/// Measure the leading pictures of the access points a cut will actually use.
///
/// **Only the ones a boundary can land on.** A cut copies from one entry
/// point to another and re-encodes the fringes; every point in between is
/// carried through untouched, and nothing is ever asked about it. So what
/// needs measuring is the run of points around each end of each range -- the
/// planner walks forward from the start until it finds one it can open a copy
/// on, and back from the end likewise, and `SKIRT` entry points is far more
/// than that walk has ever needed.
///
/// `url` is what a demuxer is given rather than what the recording is called:
/// a clip inside an image is a byte range of the image, and the name it goes
/// by opens nothing. See [`crate::input::Input::url`].
///
/// It used to be every point inside the range, which cost a seek and a short
/// read apiece. That was invisible while an index came from a walk over the
/// packets, since a walk answers for itself and this never ran. Handed the
/// sixteen thousand entry points a Blu-ray records for a two-and-a-half-hour
/// title, it took ten minutes to do what the walk it replaced took nine to
/// do -- which is to say the disc's own index bought nothing at all.
///
/// **Each point once.** A point read here is marked [`AccessPoint::measured`]
/// and passed over from then on, because the plan is made again on every edit
/// and the same boundaries come round again and again.
///
/// **By byte where the index knows it** (`byte_seek`, which is
/// [`crate::Source::byte_seekable`]). A timestamp seek on a transport stream
/// bisects the file, and on an 81 GB UHD title that is most of a second and a
/// half a point -- a minute for the forty-six points a plan over the whole
/// title reads. The entry-point map says which byte each picture begins at.
///
/// **A seam inside a range is one of its ends.** `joins` is the recording's
/// ([`crate::Source::joins`]): the planner cuts every range at a recorder's
/// seams ([`crate::plan::plan_on`]), so a copy ends on the last entry point
/// before each one and a range opens on the first after it, and those are
/// points no end the caller asked for lies near. Left unmeasured, the copy
/// before a seam ended on a guess at its terminating point's leading
/// pictures -- two, where a recorder BD-RE's had four -- and the two
/// pictures between were neither copied nor re-encoded: lost in front of a
/// seam a long cut ran across, and every picture after them compared with
/// the wrong one (5977 of 5979 on a recorder's title, 1335 "differ").
pub fn refine_leading(
    url: &str,
    video: &VideoInfo,
    start_time: f64,
    byte_seek: bool,
    points: &mut [AccessPoint],
    ranges: &[(f64, f64)],
    joins: &[crate::restamp::Seam],
) -> Result<()> {
    /// How many entry points either side of a boundary are measured.
    ///
    /// Counted in points rather than turned into seconds, because what the
    /// planner walks is points. A disc puts an entry point at every scene
    /// change, and on the UHD title measured here there are runs of them a
    /// frame apart: a stretch of seconds says nothing about how many that is.
    const SKIRT: usize = 24;
    let always_droppable = bitstream::leading_always_droppable(&video.codec);
    let mut wanted = vec![false; points.len()];
    for &(t_in, t_out) in ranges {
        let seams = joins
            .iter()
            .filter(|j| j.time > t_in && j.time < t_out)
            .flat_map(|j| [j.time, j.ends]);
        for t in [t_in, t_out].into_iter().chain(seams) {
            let i = points.partition_point(|p| p.time < t);
            let lo = i.saturating_sub(SKIRT);
            let hi = (i + SKIRT).min(points.len());
            for w in &mut wanted[lo..hi] {
                *w = true;
            }
        }
    }
    if !points.iter().zip(&wanted).any(|(p, &w)| w && !p.measured) {
        return Ok(());
    }
    let mut ictx = crate::input::demux(url)?;
    for (slot, &w) in points.iter_mut().zip(&wanted) {
        if !w || slot.measured {
            continue;
        }
        let at = (byte_seek && slot.pos >= 0).then_some(slot.pos);
        let mut window = window_at(&mut ictx, video, start_time, slot.time, at)?;
        let fd = video.frame_duration();
        let half = fd / 2.0;
        // Match on either clock: a walk reports presentation time, a
        // container's seek table reports decode time.
        //
        // **And where neither clock finds it, by the byte the index gave.** A
        // seek table's times are put on the pictures' clock by one measured
        // shift ([`table_shift`]), and where the pictures do not come at one
        // rate the shift is a frame out at some entries: a variable-rate
        // H.264 MP4 with B pictures (a phone's recording through an encoder
        // that keeps its timing) had 8 of 61 points a 60th of a second off,
        // nothing here put them back, and a cut whose copy began on one
        // stopped with "passed without being met". The window holds the
        // picture all the same, and an MP4 hands each packet over at the byte
        // its table names. Only where the clocks found nothing, so a point
        // they do find is read as it always was.
        let (pos, time) = (slot.pos, slot.time);
        let find = |window: &[PacketView]| {
            let here = |p: &PacketView| p.key && ((p.pts - time).abs() < half || (p.dts - time).abs() < half);
            // One an edit list shows ahead of one it hides: what the next edit
            // hides in front of itself is stamped among this one's pictures.
            window
                .iter()
                .position(|p| here(p) && !p.hidden)
                .or_else(|| window.iter().position(here))
                .or_else(|| at_its_byte(window, pos, time, fd))
        };
        let mut hit = find(&window).map(|i| nearest_key(&window, i, time, half));
        // Only its hidden copy ([`at_its_byte`]): a search of a table whose
        // times go back at an edit can land in the edit after. From further
        // ahead, then, until that is the front of the file.
        if hit.is_none() && window.iter().any(|p| p.hidden && p.key && p.pos == pos) {
            let mut read = 1.0;
            for ahead in [4.0, 16.0, f64::INFINITY] {
                if hit.is_some() || time <= read {
                    break;
                }
                window = window_ahead(&mut ictx, video, start_time, time, ahead)?;
                hit = find(&window).map(|i| nearest_key(&window, i, time, half));
                read = ahead;
            }
        }
        if let Some(i) = hit {
            let found = point_at(&window, i, always_droppable);
            // The same floor [`crate::scan_with`] gives the walk's points: a
            // read that lands a fraction of a microsecond below zero is the
            // first picture, not one before the file begins.
            slot.time = found.time.max(0.0);
            slot.lead_start = found.lead_start.max(0.0);
            slot.lead_indices = found.lead_indices;
            slot.droppable = found.droppable;
            // A container's seek table already gave a position; keep it
            // if this read could not better it.
            if found.pos >= 0 {
                slot.pos = found.pos;
            }
        }
        // Whether or not the read found it: a second read of the same
        // bytes would find the same thing.
        slot.measured = true;
    }
    Ok(())
}

/// How far a stretch's first entry point may be from the first picture at
/// that stretch's first byte before the map is judged not to be describing
/// the stretch at all.
///
/// Wide, deliberately. What this catches is a map that is seconds out, and a
/// map that is a frame or two out is a map doing its job: the point a
/// recorder writes is the picture a player starts at, and where it names one
/// picture either side of the one the demuxer hands back, nothing downstream
/// notices.
const STRETCH_SLACK: f64 = 1.0;

/// How far in front of its seam a stretch's pictures may end before the seam
/// is moved back to them, in frames. See [`mend_stretches`].
///
/// A quarter of a frame: nothing a stretch that runs up to its seam can
/// differ from it by (its last picture ends on the seam, to the tick), and
/// less than the shortest thing a picture can be (a field, half a frame).
const PICTURELESS: f64 = 0.25;

/// How much of a stretch's end is read for its last picture: a couple of
/// seconds at a recorder's rate, which is more than any reorder reaches.
const TAIL_BYTES: u64 = 8 << 20;

/// How much is read first. Every seam's stretch is read on every open (see
/// [`mend_stretches`]), and over a network share 8 MB a seam is seconds on a
/// title with half a dozen of them; the last picture is within a fraction of
/// a second of the end at any recorder's rate, and should this hold no
/// picture at all the whole [`TAIL_BYTES`] is read after all.
const TAIL_FIRST: u64 = 2 << 20;

/// What the read of a stretch's tail found: where its pictures end, and where
/// the pictures the recorder cut off begin.
#[derive(Default)]
struct Tail {
    /// The end of the time the last whole picture is shown for, as
    /// [`stretch_points`] gives it; `None` where the read failed or held no
    /// picture.
    end: Option<f64>,
    /// Where the pictures the recorder cut short (see [`CutShort`]) begin,
    /// where the stretch ends in them.
    broken_from: Option<u64>,
    /// The stretch's last whole key picture, where the read reached back to
    /// one.
    last_key: Option<LastKey>,
}

/// Where the pictures of the stretch `lo..hi` end -- the end of the time the
/// last of them is shown for, as [`stretch_points`] gives it -- read off the
/// stretch's tail.
fn stretch_end(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    lo: u64,
    hi: u64,
) -> Tail {
    let first = hi.saturating_sub(TAIL_FIRST).max(lo);
    match tail_read(ictx, video, start_time, first, hi) {
        Some(Tail { end: None, .. }) if first > lo => {
            tail_read(ictx, video, start_time, lo, hi).unwrap_or_default()
        }
        found => found.unwrap_or_default(),
    }
}

/// [`stretch_end`] over the last [`TAIL_BYTES`] at most, from `lo` on:
/// `None` where the read failed.
fn tail_read(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    lo: u64,
    hi: u64,
) -> Option<Tail> {
    let from = hi.saturating_sub(TAIL_BYTES).max(lo);
    if !seek_byte(ictx, from as i64) {
        return None;
    }
    let mut last = f64::NEG_INFINITY;
    let mut place = StretchRead::new(from, hi);
    let mut broken = CutShort::default();
    let mut fragments = Fragments::default();
    let mut reading = ictx.read_packets();
    for (s, p) in reading.by_ref() {
        let video_packet = s.index() == video.stream_index;
        let Some(at) = place.place(video_packet, p.position() as i64) else {
            break;
        };
        if !video_packet || at < from {
            continue;
        }
        let pts = p.pts().map(|pts| pts as f64 * video.time_base - start_time);
        let short = broken.cut_short(&p, at);
        fragments.feed(short, p.is_key(), at, pts);
        if short {
            continue;
        }
        if let Some(end) = shown_until(&p, video, start_time) {
            last = last.max(end);
        }
    }
    // As in [`stretch_points`]: half a read is not where the stretch ends.
    if reading.finished().is_err() {
        return None;
    }
    Some(Tail {
        end: last.is_finite().then_some(last),
        broken_from: fragments.broken_from,
        last_key: fragments.last_key,
    })
}

/// What a read of a stretch's picture track, in decode order, says of the
/// entry points at its end: [`Tail::broken_from`] and [`Tail::last_key`].
#[derive(Default)]
struct Fragments {
    last_key: Option<LastKey>,
    /// Whether the picture read last was cut short, so that a run of them is
    /// placed by its first.
    in_short: bool,
    broken_from: Option<u64>,
}

/// The last whole key picture of a stretch, as its own pictures have it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct LastKey {
    /// Where its stream packet begins.
    at: u64,
    /// When it is shown.
    time: f64,
    /// When the first of its leading pictures in the stretch -- whole, and
    /// in front of the seam -- is shown; `time` where it has none.
    lead: f64,
}

impl Fragments {
    /// The next picture packet: whether [`CutShort`] passed it over, whether
    /// it is a key picture, where it stands and when it is shown.
    fn feed(&mut self, short: bool, key: bool, at: u64, pts: Option<f64>) {
        if short {
            if !self.in_short {
                self.broken_from = Some(at);
            }
            self.in_short = true;
            return;
        }
        // A whole picture after them: what was cut short was damage inside
        // the stretch, not where the recorder stopped.
        self.in_short = false;
        self.broken_from = None;
        let Some(t) = pts else { return };
        // The second field of a key picture comes out of its first's stream
        // packet, and is not a key picture of its own.
        let same = self.last_key.is_some_and(|k| k.at == at);
        match &mut self.last_key {
            Some(k) if !key || same => {
                if t < k.time {
                    k.lead = k.lead.min(t);
                }
            }
            _ if key => {
                self.last_key = Some(LastKey { at, time: t, lead: t });
            }
            _ => {}
        }
    }
}

/// Where the packets of a read of the stretch that ends at byte `hi` stand.
///
/// **A read is not over at the first packet placed at or past `hi`.** A
/// demuxer hands a picture over when the next one on its track begins, and
/// the sound after the seam comes out ahead of it: stopped there, a read of a
/// recorder stretch lost the pictures in front of the seam that were still on
/// their way. So the picture track is read on to its first packet past `hi`,
/// which can only come once everything in front of it has; another track, on
/// to a tail's length past it, so that a stretch with no pictures there still
/// ends.
///
/// And a picture packet with no position of its own -- the parser hands the
/// second field of a field-coded frame over as one, after the first -- is
/// placed with the picture packet before it, not with whatever was read last:
/// placed after a packet of sound in front of the seam, the first frame of
/// the next stretch counted as this one's.
struct StretchRead {
    hi: u64,
    /// Where the last picture packet with a position was.
    video_at: u64,
    /// Where the last packet of any track with a position was.
    at: u64,
}

impl StretchRead {
    fn new(from: u64, hi: u64) -> StretchRead {
        StretchRead { hi, video_at: from, at: from }
    }

    /// The byte a packet read next stands at, on the picture track (`video`)
    /// or another, with the position the demuxer gave it; `None` once the
    /// stretch has been read to its end. A packet of another track past `hi`
    /// still comes back, for the caller to pass over.
    fn place(&mut self, video: bool, pos: i64) -> Option<u64> {
        if pos >= 0 {
            self.at = pos as u64;
            if video {
                self.video_at = pos as u64;
            }
        }
        if video {
            (self.video_at < self.hi).then_some(self.video_at)
        } else {
            (self.at < self.hi.saturating_add(TAIL_BYTES)).then_some(self.at)
        }
    }
}

/// The pictures a recorder cut off when it stopped, in a read of a stretch's
/// picture track.
///
/// **A recorder stops in the middle of a picture.** The last stream packet in
/// front of most seams measured here is short of its own length, and is often
/// a reference picture sent ahead of the pictures shown before it, which were
/// never written: a P picture stamped three frames past the last whole one, or
/// an I picture, of which the first field or a part of it arrived. It decodes
/// to a fragment, if at all, and the parser hands what follows it over as a
/// further "picture" with a time of its own invented (a third of a second on).
/// Neither is where the stretch's pictures end.
///
/// **The demuxer marks the picture BEFORE it.** libavformat's parser hands a
/// picture over only once it has seen where the next one begins -- that is,
/// while it reads the next stream packet -- and stamps it with the flags of
/// that packet. So a stream packet that is cut short shows up as a corrupt
/// flag on the picture (or field) in front of it, which is whole, and the
/// picture cut short itself comes out unflagged. Read the other way round,
/// the flag left a whole second field out (half a frame early) at 13 of the
/// 71 Sony seams measured against a decoder, and counted the cut-off field
/// (two and a half to three frames late) at 20. So the picture AFTER a corrupt
/// one is passed over, and with it everything else the parser hands over out
/// of that same stream packet -- the packets after it with no position of
/// their own, or with that same position again -- until one that begins
/// somewhere else -- both fields of a picture whose second field comes out of
/// that packet as well. That last shape is the one this gives up on: at 7 of
/// those 71 seams the stream packet after the flag holds a key picture with
/// both its fields (and is flagged itself), and it decodes when the stream
/// stops at the seam's byte; nothing in the packets tells it from a picture
/// that does not, so it is left out and the stretch ends one picture early.
#[derive(Default)]
struct CutShort {
    /// Where the stream packet the picture cut short came out of begins,
    /// while what comes after it is still out of that packet.
    open: Option<u64>,
    /// Whether the picture packet read last was marked corrupt: what it
    /// says is that the stream packet read NEXT was cut short.
    flagged: bool,
}

impl CutShort {
    /// Whether picture packet `p`, standing at `at` (see [`StretchRead`]),
    /// is part of a picture the recorder cut short.
    fn cut_short(&mut self, p: &ff::Packet, at: u64) -> bool {
        if self.open.is_some_and(|o| p.position() >= 0 && p.position() as u64 != o) {
            self.open = None;
        }
        if std::mem::replace(&mut self.flagged, p.is_corrupt()) {
            self.open = Some(at);
        }
        self.open.is_some()
    }
}

/// When the picture in packet `p` stops being shown, on the clock the points
/// are on: its presentation time and the time it occupies.
///
/// **The end, not the start.** A seam's `ends` is where a range across it
/// stops, and a range stops in front of the instant it is given: ended on the
/// last picture's own instant, it left that picture out -- on the 4K
/// recorder title whose playlist ends a stretch on the end of its last
/// picture, the default cut lost one at three seams, and a `--keep` across a
/// mended seam wrote 174 of the 175 pictures asked for.
///
/// The time a picture occupies is what the demuxer's parser says of it: half
/// a frame for one field of a field-coded frame (a recorder's 1080i hands the
/// two over as two packets, the second stamped half a frame on), a frame and
/// a half or two for a picture whose repeat flags hold it. Where the parser
/// said nothing, a frame -- and never more than three, which is the most any
/// repeat flag holds a picture for.
fn shown_until(p: &ff::Packet, video: &VideoInfo, start_time: f64) -> Option<f64> {
    let pts = p.pts()? as f64 * video.time_base - start_time;
    let fd = video.frame_duration();
    let held = p.duration() as f64 * video.time_base;
    let held = if held > 0.0 { held.min(3.0 * fd) } else { fd };
    Some(pts + held)
}

/// The first key picture at or after `byte`, on the clock the points are on.
///
/// Placed by byte rather than by time on purpose: the question being asked is
/// what the stream holds at a position, and the times are the very thing
/// under suspicion.
fn key_at_byte(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    byte: u64,
) -> Option<f64> {
    if !seek_byte(ictx, byte as i64) {
        return None;
    }
    for (s, p) in ictx.read_packets().take(8192) {
        if s.index() != video.stream_index || !p.is_key() {
            continue;
        }
        if p.position() >= 0 && (p.position() as u64) < byte {
            continue;
        }
        if let Some(pts) = p.pts() {
            return Some(pts as f64 * video.time_base - start_time);
        }
    }
    None
}

/// The entry points one stretch of a clip really has, read off the stream.
///
/// Shaped like the ones [`DiscIndex`] hands over rather than like the walk's:
/// where the leading pictures go is not asked, because the caller is mending
/// an index that never said and [`refine_leading`] measures the handful that
/// matter. What this supplies is the pair the map got wrong — a time and the
/// byte it belongs to.
/// Comes back with where the stretch's pictures end as well, which is the
/// other thing the map got wrong: a sequence whose entries are six seconds
/// out also has a span six seconds too long, and a range planned to that span
/// asks the cutter to re-encode a window with nothing in it.
fn stretch_points(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    lo: u64,
    hi: u64,
) -> (Vec<AccessPoint>, Option<f64>) {
    if !seek_byte(ictx, lo as i64) {
        return (Vec::new(), None);
    }
    let mut out = Vec::new();
    let mut last = f64::NEG_INFINITY;
    let mut place = StretchRead::new(lo, hi);
    let mut broken = CutShort::default();
    let mut reading = ictx.read_packets();
    for (s, p) in reading.by_ref() {
        let video_packet = s.index() == video.stream_index;
        let Some(read_at) = place.place(video_packet, p.position() as i64) else {
            break;
        };
        if !video_packet || read_at < lo || broken.cut_short(&p, read_at) {
            continue;
        }
        let Some(pts) = p.pts() else { continue };
        let t = pts as f64 * video.time_base - start_time;
        if let Some(end) = shown_until(&p, video, start_time) {
            last = last.max(end);
        }
        if p.is_key() {
            out.push(AccessPoint {
                time: t,
                lead_start: t,
                lead_indices: Vec::new(),
                droppable: true,
                pos: read_at as i64,
                measured: false,
            });
        }
    }
    // A stretch whose reading stopped at errors -- a share that went away --
    // is not mended: its fresh points would be the half that was read, and
    // an index is kept with them (the map's source says it was read whole),
    // after which the check above finds the stretch agreeing with itself
    // and never reads it again. Left unmended, the next open asks again.
    if reading.finished().is_err() {
        return (Vec::new(), None);
    }
    drop(reading);
    // Where the last picture stops being shown, not its own instant: see
    // [`shown_until`].
    let end = last.is_finite().then_some(last);
    (out, end)
}

/// Replace the entry points of any stretch whose map does not describe it.
///
/// **A recorder can write a map that is not about the stream it sits beside.**
/// The clips a BD recorder writes hold several arrival-time sequences (see
/// [`crate::restamp`]), and on one of the twenty measured here the fourth
/// sequence's entries carry times six seconds ahead of the pictures at the
/// positions they name — and the first two of them a further 11.65 seconds,
/// which is one turn of the eleven bits a fine entry keeps. Nothing in the
/// map says so. What the cut saw was an entry point that was "passed without
/// being met": it seeked to a time the map gave, read forward, and the
/// picture it was promised was eight seconds further on. That stopped the
/// whole recording, and it was the one title of twenty that could not be
/// written.
///
/// So each stretch is asked one question that costs a seek and a short read:
/// is the first picture at your first byte the one your first entry point
/// names? Where it is not, the stretch's entries are thrown away and the
/// stream is read for them instead — that stretch only, which is a few
/// hundred megabytes rather than the whole clip, and only on a clip that
/// carries seams at all.
///
/// **Every seam is moved back to where the pictures in front of it end.** A
/// recorder's sequence table gives nearly every stretch a span longer than
/// the pictures in it: on the twenty-six recorder titles measured here (four
/// discs of 1080i and one of 4K), 70 of 96 seams stood 0.1 to 2.2 s after
/// the last picture in front of them, and on the clip whose map had to be
/// mended, 8.8 s. A range run across such a seam was planned up to the seam
/// and wrote the clock with no picture in it as a held picture and silence.
/// So the tail of the stretch in front of each seam is read -- the first
/// stretch's too, which nothing else here looks at -- and `ends` set to where
/// its last picture stops being shown, wherever that is more than
/// [`PICTURELESS`] of a frame in front of it. Only ever pulled back, never
/// pushed out: a seam is where the recorder stopped, and the sequence after it
/// begins where the table says. It costs a read of the last few megabytes of
/// each stretch on every open: nothing keeps `ends` (the seek index holds
/// points, not seams).
///
/// `walked` says the points were read off the stream itself -- a walk, held or
/// fresh -- and then only the seams are looked at: a walk cannot disagree with
/// what it read, and its points carry what the leading pictures are, which a
/// stretch read for its entry points here would throw away. The seams it does
/// need: the walk reads the pictures, not where the table says they stop, and
/// a clip walked because its map could not be read (or asked to be walked)
/// otherwise kept every span the table gives -- 8.8 s of nothing in a
/// `--keep` across the stretch above. And of its points, those the recorder
/// cut short go: see below.
///
/// Returns where it mended, for the caller to say so.
pub fn mend_stretches(
    url: &str,
    video: &VideoInfo,
    start_time: f64,
    joins: &mut [crate::restamp::Seam],
    points: &mut Vec<AccessPoint>,
    walked: bool,
) -> Result<Vec<f64>> {
    if joins.is_empty() {
        return Ok(Vec::new());
    }
    let mut ictx = crate::input::demux(url)?;
    let mut mended = Vec::new();
    // Where the pictures of the stretch in front of seam `i` were found to
    // end while it was read whole for its points.
    let mut read_to: Vec<Option<f64>> = vec![None; joins.len()];
    for i in 0..joins.len() {
        if walked {
            break;
        }
        let (at, time) = (joins[i].at, joins[i].time);
        let hi = joins.get(i + 1).map_or(u64::MAX, |j| j.at);
        let Some(first) = key_at_byte(&mut ictx, video, start_time, at) else {
            continue;
        };
        let claimed = points
            .iter()
            .find(|p| p.pos >= 0 && (p.pos as u64) >= at && (p.pos as u64) < hi)
            .map(|p| p.time);
        // **A stretch mended once is kept mended**: the fresh points go into
        // the seek index and agree with the stream from then on, so the next
        // open passes over it here. Its seam is not kept -- nothing keeps a
        // seam -- and is found again below, as every other one is.
        if claimed.is_some_and(|t| (t - first).abs() <= STRETCH_SLACK) {
            continue;
        }
        let (fresh, end) = stretch_points(&mut ictx, video, start_time, at, hi);
        if fresh.is_empty() {
            continue;
        }
        points.retain(|p| p.pos < 0 || (p.pos as u64) < at || (p.pos as u64) >= hi);
        points.extend(fresh);
        points.sort_by(|a, b| {
            a.time
                .partial_cmp(&b.time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if let Some(slot) = read_to.get_mut(i + 1) {
            *slot = end;
        }
        mended.push(time);
    }
    let short = video.frame_duration() * PICTURELESS;
    for i in 0..joins.len() {
        let lo = i.checked_sub(1).map_or(0, |k| joins[k].at);
        let hi = joins[i].at;
        let tail = match read_to[i] {
            Some(end) => Tail {
                end: Some(end),
                ..Tail::default()
            },
            None => stretch_end(&mut ictx, video, start_time, lo, hi),
        };
        let seam = &mut joins[i];
        if let Some(end) = tail.end {
            if seam.ends - end > short {
                seam.ends = end;
            }
        }
        // **A walk takes the recorder's fragments for entry points.** What
        // the recorder cut off as it stopped can be a key picture, or the
        // first field of one, and the walk -- which reads packets, not
        // pictures -- keeps it as a point: at one Sony seam a cut-short key
        // field 0.07 s past `ends`, with its byte still in front of the
        // seam. A copy across the seam ended on it, so the copy wrote every
        // picture in front of its byte, and the re-encode from its leading
        // pictures up to `ends` wrote three of them again (158 pictures
        // written for 155, and every copied one after the seam a picture
        // off). So a walked stretch keeps no point at or past `ends`, nor
        // at or past where its fragments begin.
        //
        // **Nor a last key picture whose leading pictures are not its
        // own.** The walk gives a point the pictures stamped before it up
        // to the next key picture, and in front of a seam that is a
        // fragment the recorder cut short (a B stamped before the stretch's
        // last whole key picture), or the pictures the next stretch opens
        // with before its first key picture, which belong to a GOP that was
        // never written (a third of a second before the seam). A copy ended
        // on the point, and the re-encode from that early instant to `ends`
        // wrote them: one and two pictures too many at two seams, and every
        // copied picture after them one or two off. Such a point goes too.
        //
        // Without them the cut ends on the point in front and re-encodes up
        // to `ends`, as it does off the disc's own map. On every open, a
        // walk held in a seek index too: nothing of this is kept but the
        // points, and those agree once dropped.
        if walked {
            let stop = seam.ends - short;
            let broken = tail.broken_from.unwrap_or(u64::MAX);
            let foreign = tail.last_key.filter(|k| k.at >= lo && k.at < hi);
            points.retain(|p| {
                let Ok(pos) = u64::try_from(p.pos) else { return true };
                if pos < lo || pos >= hi {
                    return true;
                }
                if p.time >= stop || pos >= broken {
                    return false;
                }
                !foreign.is_some_and(|k| pos == k.at && p.lead_start < k.lead - short)
            });
        }
    }
    Ok(mended)
}

/// Packets around one access point, in decode order.
fn window_at(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    at: f64,
    byte: Option<i64>,
) -> Result<Vec<PacketView>> {
    // Straight to the picture's own packet where the index says where it is,
    // and a timestamp seek a second short of it otherwise. Should the read
    // from the byte not find it there, the timestamp is tried instead.
    if let Some(pos) = byte {
        let placed = seek_byte(ictx, pos);
        if placed {
            let out = window_from(ictx, video, start_time, at, Some(pos))?;
            if out.iter().any(|p| p.key && p.pos == pos) {
                return Ok(out);
            }
        }
    }
    window_ahead(ictx, video, start_time, at, 1.0)
}

/// [`window_at`], read from a seek by time `ahead` seconds short of it.
fn window_ahead(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    at: f64,
    ahead: f64,
) -> Result<Vec<PacketView>> {
    // The front of the file where that is at or before the start: a seek
    // aimed at the container's own start lands past the first entry picture
    // on a transport stream, and the first point was then never found.
    let target = if at - ahead > 0.0 {
        (((at - ahead) + start_time) * ff::ffi::AV_TIME_BASE as f64) as i64
    } else {
        crate::input::head_seek(ictx)
    };
    let _ = ictx.seek(target, ..target);
    past_stamp(ictx);
    window_from(ictx, video, start_time, at, None)
}

/// The packets from wherever `ictx` stands up to the access point after `at`.
///
/// `landed` is the byte a read was placed on, where it was placed by byte.
/// Then the picture wanted is the one that begins *there*, and nothing else
/// will do: in a run of entry points a frame apart, the next picture's decode
/// time is this one's presentation time, and matching on either clock took
/// the neighbour for it. Where the first key picture out is some other one,
/// the demuxer dropped the packet on the seek -- it does, when the read
/// before stopped on that very packet -- and this gives up at once rather
/// than read on to the cap, which on 4K is a hundred megabytes for nothing.
fn window_from(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    start_time: f64,
    at: f64,
    landed: Option<i64>,
) -> Result<Vec<PacketView>> {
    let mut out = Vec::new();
    let mut target: Option<usize> = None;
    // The target is an entry point libavformat does not flag: see below.
    let mut unflagged = false;
    let mut judge = crate::leadrefs::Judge::new(&video.codec, video.framing);
    let mut reading = ictx.read_packets();
    for (s, p) in reading.by_ref() {
        if s.index() != video.stream_index {
            continue;
        }
        let Some(pts) = p.pts() else {
            // Half a picture all the same, to the judge; see [`walk`].
            if let Some(d) = p.data() {
                judge.feed(out.len(), false, None, d);
            }
            continue;
        };
        let t = pts as f64 * video.time_base - start_time;
        let d = p.dts().unwrap_or(pts) as f64 * video.time_base - start_time;
        let half = video.frame_duration() / 2.0;
        let here = match landed {
            Some(byte) => p.position() as i64 == byte,
            None => (t - at).abs() < half || (d - at).abs() < half,
        };
        // **An entry point libavformat does not flag**: an AVCHD disc's map
        // enters on I pictures that are not IDR and carry no recovery point.
        // Where the picture asked about is one, it is the target, and the
        // window reads every such picture as an entry point -- the next one
        // is where it stops -- as the copy does (`copy_segment` in
        // [`crate::cut`]). Found nowhere, its leading pictures were never
        // measured, and a copy that ended on one lost the two B pictures
        // shown before it. A window whose target is flagged is read as it
        // always was.
        let unmarked = |p: &ff::Packet| {
            !p.is_key()
                && video.codec == "h264"
                && p.data().is_some_and(|d| bitstream::h264_unmarked_intra(d, video.framing))
        };
        if target.is_none() && here && unmarked(&p) {
            unflagged = true;
        }
        let key = p.is_key() || (unflagged && unmarked(&p));
        if target.is_none() && key && here {
            target = Some(out.len());
        }
        if landed.is_some() && target.is_none() && (key || d > at + 1.0) {
            break;
        }
        let reference = p
            .data()
            .map(|d| bitstream::is_reference(d, &video.codec, video.framing, video.vc1.as_ref()))
            .unwrap_or(true);
        if let Some(data) = p.data() {
            judge.feed(out.len(), key, Some(t), data);
        }
        out.push(PacketView {
            pts: t,
            dts: d,
            dts_stated: true,
            key,
            reference,
            pos: p.position() as i64,
            unreferenced: None,
            hidden: crate::hidden_by_edit(&p),
        });
        // Stop at the *next* access point: everything between it and the
        // target is what the target's leading pictures could be. Matching on
        // DTS means the target's own PTS is already past `at`, so the test
        // has to be against the target itself, not against `at`.
        if let Some(ti) = target {
            let last = out.len() - 1;
            if last > ti && out[last].key && out[last].pts > out[ti].pts + half {
                break;
            }
        }
        if out.len() > 4096 {
            break;
        }
    }
    // A read that stopped at errors the recording kept giving -- a share
    // that went away -- is not a read that found nothing. Taken for one, the
    // point it was asked about was marked as read with the table's guess
    // still on it, and the seek index keeps that mark: the guess -- a GOP
    // assumed closed -- stood on every later open.
    reading.finished()?;
    // The window stops at the next entry point, so a leading picture still
    // held there is one nothing has been seen to leave alone: needed.
    for (id, free) in judge.finish(false) {
        if let Some(p) = out.get_mut(id).filter(|p| p.key) {
            p.unreferenced = Some(free);
        }
    }
    Ok(out)
}

/// How many places to read the pictures at when the index did not count them.
///
/// The figure being measured is a ratio that holds steady across a recording,
/// not the rate itself, so this does not have to be many. See
/// [`sample_bit_rate`].
pub const SAMPLE_POINTS: usize = 24;

/// And how much of the recording to read at each of them.
///
/// Measured between two entry points rather than over a stopwatch, so this is
/// a floor: a sample runs to the first entry point at least this far on.
pub const SAMPLE_SECONDS: f64 = 2.0;

/// What the pictures weigh, measured here and there rather than counted.
///
/// A disc's entry-point map says where every picture a player may start at is
/// and nothing whatever about how big any of them are, so a recording read out
/// of one arrives with no rate on it. That figure is what `--fit` sizes a disc
/// from and what a re-encoded stretch is written at, and what stood in for it
/// -- the whole file's rate, less a tenth for the sound -- is a guess.
/// Measured against six broadcast recordings written to a BDAV disc the guess
/// was 2.1% low: the pictures are 92.0% of what the file weighs there and the
/// guess says 90%. Two percent of a disc is a quarter of a gigabyte, and a
/// disc a quarter of a gigabyte too large is four hours of writing and a
/// coaster.
///
/// **What is read is the share, not the rate.** A broadcast recording's rate
/// over any two seconds of it has nothing to do with its rate over the hour:
/// the twenty-four windows sampled on the recording measured here run from 5
/// to 14 Mbit/s against an average of 11, and their mean lands within about
/// five percent of it -- which is five percent of a disc, no better than the
/// guess it replaces. The *share* the pictures take of those bytes is the
/// steady thing: 0.875 to 0.937 across the same windows, and byte-weighted
/// 0.920 against a counted 0.9195.
///
/// So the share is what the reading is for, and the rate it is applied to
/// comes from the map itself -- the bytes between its first entry point and
/// its last, over the time between them -- which is exact and costs nothing.
/// Tens of megabytes read, and on that recording the answer lands 0.3% from
/// the counted one.
///
/// **Between two points of the map, not over a span of timestamps.** A window
/// ended on the timestamps as they come out would stop mid-reorder and leave
/// two or three pictures of its own span unweighed. The map's positions bound
/// the bytes at both ends and the same positions bound the window they are
/// divided by, so the two agree by construction.
pub fn sample_bit_rate(
    ictx: &mut ff::format::context::Input,
    video: &VideoInfo,
    points: &[AccessPoint],
) -> Option<f64> {
    // Only the points the stream can be opened at, in the order they sit in
    // the file.
    let placed: Vec<&AccessPoint> = points.iter().filter(|p| p.pos >= 0).collect();
    if placed.len() < 2 {
        return None;
    }
    // What the recording as a whole runs at, off the map. The last entry
    // point is not the last picture and the first is not always the first
    // byte, so this is the rate across what the map covers rather than
    // across the file -- which is the same rate, and is the one the samples
    // below are a share of.
    let (first, last) = (placed[0], placed[placed.len() - 1]);
    if last.pos <= first.pos || last.time <= first.time {
        return None;
    }
    let stream_rate = (last.pos - first.pos) as f64 * 8.0 / (last.time - first.time);

    // Each sample runs from one point to the first that is SAMPLE_SECONDS
    // further on, so the starts come from everything with room for one
    // behind it.
    let starts: Vec<usize> = (0..placed.len())
        .filter(|&i| last.time - placed[i].time >= SAMPLE_SECONDS)
        .collect();
    if starts.is_empty() {
        return None;
    }
    let want = SAMPLE_POINTS.min(starts.len());
    let (mut pictures, mut window) = (0u64, 0u64);
    for k in 0..want {
        let i = starts[k * starts.len() / want];
        let from = placed[i];
        let Some(to) = placed[i + 1..]
            .iter()
            .find(|p| p.time - from.time >= SAMPLE_SECONDS)
        else {
            continue;
        };
        // A map whose positions do not climb is one this cannot measure
        // against: the sample is skipped rather than counted backwards.
        if to.pos <= from.pos {
            continue;
        }
        if !seek_byte(ictx, from.pos) {
            continue;
        }
        let (mut took, mut read_at) = (0u64, from.pos);
        let mut reading = ictx.read_packets();
        for (s, p) in reading.by_ref() {
            if p.position() >= 0 {
                read_at = p.position() as i64;
            }
            if read_at >= to.pos {
                break;
            }
            if s.index() == video.stream_index && read_at >= from.pos {
                took += p.size() as u64;
            }
        }
        // A read that stopped at errors -- a share that went away -- weighed
        // part of the window against the whole of it, and the low share it
        // gave is kept in the seek index with the disc's points.
        if took == 0 || reading.finished().is_err() {
            continue;
        }
        pictures += took;
        window += (to.pos - from.pos) as u64;
    }
    if window == 0 {
        return None;
    }
    // Byte-weighted on purpose: a busy window is more of the recording than a
    // quiet one, and it is the recording's own share that is wanted.
    let share = pictures as f64 / window as f64;
    (share * stream_rate)
        .into_finite()
        .filter(|r| *r > 0.0 && share < 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(time: f64, pos: i64) -> AccessPoint {
        AccessPoint {
            time,
            lead_start: time,
            lead_indices: Vec::new(),
            droppable: true,
            pos,
            measured: true,
        }
    }

    /// Entry points as an index holds them: sorted by time.
    fn by_time(mut points: Vec<AccessPoint>) -> Vec<AccessPoint> {
        points.sort_by(|a, b| a.time.total_cmp(&b.time));
        points
    }

    /// Fields in the order they are decoded, by frame number, and which of
    /// them are taken for the beginning of a picture.
    #[test]
    fn a_lost_field_puts_no_other_pair_out() {
        let fd = 1001.0 / 30000.0;
        let begin = |fields: &[Option<f64>], fd: f64| -> Vec<f64> {
            let (mut pairs, mut out) = (FieldPairs::default(), Vec::new());
            for &n in fields {
                let at = n.map(|n| n * 1001.0 / 30000.0);
                let (second, was_first) = pairs.step(true, at, fd);
                out.extend(was_first);
                out.extend(at.filter(|_| !second));
            }
            out.iter().map(|t| (t / 1001.0 * 60000.0).round() / 2.0).collect()
        };
        let order = [3.0, 1.0, 2.0, 6.0, 4.0, 5.0, 9.0, 7.0, 8.0];
        let whole: Vec<Option<f64>> = order.iter().flat_map(|&n| [Some(n), Some(n + 0.5)]).collect();
        assert_eq!(begin(&whole, fd), order);
        // A rate stated in fields.
        assert_eq!(begin(&whole, fd / 2.0), order);
        // Whichever is lost, the last pictures begin on their first fields.
        for lost in 0..12 {
            let mut fields = whole.clone();
            fields.remove(lost);
            assert_eq!(begin(&fields, fd)[6..], order[6..], "field {lost}");
        }
        // No times on the second ones, and one time that is damage.
        let bare: Vec<_> = order.iter().flat_map(|&n| [Some(n), None]).collect();
        assert_eq!(begin(&bare, fd), order);
        for hit in 0..whole.len() {
            let mut fields = whole.clone();
            fields[hit] = Some(4000.0);
            let mut want = order.to_vec();
            if hit % 2 == 0 {
                want[hit / 2] = 4000.0;
            }
            assert_eq!(begin(&fields, fd), want, "field {hit}");
        }
    }

    /// A key picture two edits share is met at its byte where it is shown.
    #[test]
    fn a_key_two_edits_share_is_the_one_shown() {
        let fd = 1.0 / 30.0;
        let at = |pts: f64, pos: i64, hidden: bool| PacketView {
            pts,
            dts: pts - 2.0 * fd,
            dts_stated: true,
            key: true,
            reference: true,
            pos,
            unreferenced: None,
            hidden,
        };
        // Hidden in the second edit, ahead of or behind the copy shown.
        let twice = [at(0.759, 700, true), at(0.0, 48, false), at(2.002, 700, false), at(2.761, 900, false)];
        for time in [2.002, 2.05, 0.8, 12.0] {
            assert_eq!(at_its_byte(&twice, 700, time, fd), Some(2), "{time}");
        }
        // Shown in both: the nearer.
        let both = [at(0.759, 700, false), at(2.002, 700, false)];
        assert_eq!(at_its_byte(&both, 700, 0.8, fd), Some(0));
        assert_eq!(at_its_byte(&both, 700, 1.9, fd), Some(1));
        // One alone, however far off behind a hold; only the hidden one; two
        // fields; none.
        assert_eq!(at_its_byte(&both[1..], 700, 60.0, fd), Some(0));
        assert_eq!(at_its_byte(&twice[..2], 700, 2.0, fd), None);
        let fields = [at(1.0, 700, false), at(1.0 + fd / 2.0, 700, false)];
        assert_eq!(at_its_byte(&fields, 700, 1.1, fd), Some(0));
        assert_eq!(at_its_byte(&both, 1, 2.0, fd), None);
        assert_eq!(at_its_byte(&both, -1, 2.0, fd), None);
    }

    /// Of key pictures closer together than half the average frame, the one
    /// the index means.
    #[test]
    fn the_nearest_key_is_the_entry_point() {
        let at = |pts: f64, key: bool| PacketView {
            pts,
            dts: pts,
            dts_stated: true,
            key,
            reference: true,
            pos: -1,
            unreferenced: None,
            hidden: false,
        };
        let close: Vec<_> = (0..4).map(|n| at(9.0 + f64::from(n) / 30.0, true)).collect();
        for (n, p) in close.iter().enumerate() {
            assert_eq!(nearest_key(&close, 0, p.pts, 1.0 / 26.0 + 0.1), n);
        }
        // Not another a clock's rounding nearer, nor one that is no key; and
        // one found by its byte or its decode time stands.
        let even = [at(1.0, true), at(1.0005, true), at(1.02, false), at(1.04, true)];
        assert_eq!(nearest_key(&even, 0, 1.0005, 0.02), 0);
        assert_eq!(nearest_key(&even, 0, 1.019, 0.02), 0);
        assert_eq!(nearest_key(&even, 0, 1.04, 0.02), 0);
    }

    /// Lost fields do not make a recorder's 1080i one whose pictures vary;
    /// pictures that come twice as fast for a while do, fields or none.
    #[test]
    fn lost_fields_are_not_a_varying_rate() {
        let fd = 1001.0 / 30000.0;
        let (mut pairs, mut shown) = (FieldPairs::default(), Vec::new());
        // P, B, B; the first field of the first B lost in every tenth group.
        for g in 0..200 {
            for (k, n) in [2.0, 0.0, 1.0].into_iter().enumerate() {
                for half in [0.0, 0.5] {
                    if g % 10 == 3 && k == 1 && half == 0.0 {
                        continue;
                    }
                    let t = (f64::from(g) * 3.0 + n + half) * fd;
                    // In ticks of 90 kHz, 1502 and 1501 in turn, as a recorder has them.
                    let t = (t * 90_000.0 - 1e-6).ceil() / 90_000.0;
                    let (second, was_first) = pairs.step(true, Some(t), fd);
                    shown.extend(was_first);
                    shown.extend((!second).then_some(t));
                }
            }
        }
        shown.sort_by(f64::total_cmp);
        assert!(varies(&shown, fd));
        assert!(!varies(&without_lone_fields(&shown, fd), fd));
        let from = shown.len() as f64 * fd + 1.0;
        shown.extend((0..20).map(|n| from + f64::from(n) * fd * 0.4999));
        assert!(varies(&without_lone_fields(&shown, fd), fd));
        assert!(without_lone_fields(&[], fd).is_empty());
    }

    /// An IBBP stream at 30 fps in decode order (I/P shown three frames on,
    /// B pictures in their places), `n` pictures long.
    fn ibbp(n: usize) -> Vec<PacketView> {
        let f = 1.0 / 30.0;
        (0..n)
            .map(|i| {
                let ip = i % 3 == 0;
                let pts = if ip { (i + 2) as f64 * f } else { (i - 1) as f64 * f };
                PacketView {
                    pts,
                    dts: i as f64 * f - 2.0 * f,
                    dts_stated: true,
                    key: i % 15 == 0,
                    reference: ip,
                    pos: i as i64,
                    unreferenced: None,
                    hidden: false,
                }
            })
            .collect()
    }

    /// Which of `packets` [`strays`] takes for damage, and whether each is
    /// put back within a quarter of a frame of `want`'s time.
    fn stray_ids(packets: &[PacketView], want: &[PacketView]) -> Vec<usize> {
        let f = 1.0 / 30.0;
        strays(packets, f)
            .into_iter()
            .inspect(|&(i, at)| assert!((at - want[i].pts).abs() < f / 4.0, "{i}: {at} for {}", want[i].pts))
            .map(|(i, _)| i)
            .collect()
    }

    #[test]
    fn damage_to_an_i_or_p_pictures_time_alone_is_a_stray() {
        let clean = ibbp(3000);
        // One P picture's shown time 4444 s ahead, its decode time untouched.
        let mut hit = ibbp(3000);
        hit[1200].pts += 4444.0;
        assert_eq!(stray_ids(&hit, &clean), vec![1200]);
        // Its decode time hit as well, as before.
        let mut both = ibbp(3000);
        both[1200].pts += 4444.0;
        both[1200].dts -= 11552.0;
        assert_eq!(stray_ids(&both, &clean), vec![1200]);
        // A key picture: given back its time, so its entry point is where
        // the copy meets it.
        let mut key = ibbp(3000);
        key[1200].pts += 4444.0;
        assert!(key[1200].key);
        assert_eq!(stray_ids(&key, &clean), vec![1200]);
        for (i, at) in strays(&key, 1.0 / 30.0) {
            key[i].pts = at;
        }
        let points = points_from(&key, "mpeg2video");
        let p = points.iter().find(|p| p.pos == 1200).unwrap();
        // And its leading pictures, the two B pictures decoded after it, are
        // its own again, not the whole GOP.
        assert!((p.time - clean[1200].pts).abs() < 1.0 / 120.0, "{}", p.time);
        assert!((p.lead_start - clean[1201].pts).abs() < 1e-9 && p.lead_indices == vec![1, 2]);
        // Two within a few pictures of each other, the later further out,
        // and three in a row: each its own.
        let mut two = ibbp(3000);
        two[1200].pts += 4444.0;
        two[1209].pts += 5000.0;
        assert_eq!(stray_ids(&two, &clean), vec![1200, 1209]);
        let mut row = ibbp(3000);
        for i in [1200, 1203, 1206] {
            row[i].pts += 4444.0;
        }
        assert_eq!(stray_ids(&row, &clean), vec![1200, 1203, 1206]);
        // A B picture, whose PES has no decode time: libavformat hands its
        // damaged shown time over for one. The first B decoded after its
        // reference, and the second.
        for i in [1201, 1202] {
            let mut b = ibbp(3000);
            b[i].pts += 4444.0;
            b[i].dts = b[i].pts;
            assert_eq!(stray_ids(&b, &clean), vec![i]);
        }
        // In the last REORDERED pictures of the recording.
        let mut end = ibbp(3000);
        end[2961].pts += 4444.0;
        assert_eq!(stray_ids(&end, &clean), vec![2961]);
        // The last picture shown after a long still, with the B pictures
        // shown ahead of it decoded after it: the recording's end.
        let mut still = ibbp(300);
        let last = still.len() - 3;
        still[last].pts += 120.0;
        assert!(strays(&still, 1.0 / 30.0).is_empty());
        // A long still mid-recording: what is decoded after it is shown
        // after it.
        let mut held = ibbp(3000);
        for p in &mut held[1200..] {
            p.pts += 120.0;
            p.dts += 120.0;
        }
        for p in &mut held[1201..1203] {
            p.pts -= 120.0;
        }
        assert!(strays(&held, 1.0 / 30.0).is_empty());
        // The same near the end: fewer than REORDERED after it.
        let mut late = ibbp(3000);
        for p in &mut late[2970..] {
            p.pts += 120.0;
            p.dts += 120.0;
        }
        for p in &mut late[2971..2973] {
            p.pts -= 120.0;
        }
        assert!(strays(&late, 1.0 / 30.0).is_empty());
        assert!(strays(&ibbp(3000), 1.0 / 30.0).is_empty());
    }

    /// The three shapes of damage the rule once left: a time hit by less
    /// than a minute, a time hit backwards, and a hit near the end of the
    /// recording -- each put back; and the ordinary shapes next to them (a
    /// hold of a few seconds, a clock that jumps either way, the last
    /// picture after a still, a stream without B pictures) left alone.
    #[test]
    fn damage_shorter_backwards_or_near_the_end_is_a_stray() {
        let f = 1.0 / 30.0;
        let clean = ibbp(3000);
        // Shorter than a minute: one bit of a PES time is 5.8, 11.7, 23.3 or
        // 46.6 s. A P, a key, and both B pictures (decode time = the hit).
        for d in [5.83, 11.65, 23.3, 46.6] {
            for i in [1200, 1203, 1201, 1202] {
                let mut hit = ibbp(3000);
                hit[i].pts += d;
                if i % 3 != 0 {
                    hit[i].dts = hit[i].pts;
                }
                assert_eq!(stray_ids(&hit, &clean), vec![i], "+{d} at {i}");
            }
        }
        // Backwards, a P, a key and a B, by a little and by a lot.
        for d in [6.0, 35.0, 4444.0] {
            for i in [1200, 1203, 1201] {
                let mut hit = ibbp(3000);
                hit[i].pts -= d;
                if i % 3 != 0 {
                    hit[i].dts = hit[i].pts;
                }
                assert_eq!(stray_ids(&hit, &clean), vec![i], "-{d} at {i}");
            }
        }
        // Near the end: a P with 14 pictures after it, a key with 29.
        for (i, d) in [(2985, 4444.0), (2985, 30.0), (2970, 4444.0)] {
            let mut hit = ibbp(3000);
            hit[i].pts += d;
            assert_eq!(stray_ids(&hit, &clean), vec![i], "+{d} at {i} near the end");
        }
        // Holds of a few seconds to a minute, mid-recording and near the end,
        // and the last picture after a still of that length.
        for d in [5.5, 8.0, 30.0, 59.0] {
            for from in [1200, 2970, 2988] {
                let mut held = ibbp(3000);
                for p in &mut held[from..] {
                    p.pts += d;
                    p.dts += d;
                }
                for p in &mut held[from + 1..from + 3] {
                    p.pts -= d;
                }
                assert!(strays(&held, f).is_empty(), "hold {d} at {from}");
            }
            let mut still = ibbp(300);
            let last = still.len() - 3;
            still[last].pts += d;
            assert!(strays(&still, f).is_empty(), "still {d}");
        }
        // A clock that jumps on or back, mid-recording and near the end.
        for d in [-4444.0, -100.0, -8.0, 8.0, 100.0] {
            for from in [1200, 2985] {
                let mut jump = ibbp(3000);
                for p in &mut jump[from..] {
                    p.pts += d;
                    p.dts += d;
                }
                assert!(strays(&jump, f).is_empty(), "jump {d} at {from}");
            }
        }
        // A stream with no B pictures: hit near its end, and its last
        // picture after a still.
        let ipp = |n: usize| -> Vec<PacketView> {
            (0..n)
                .map(|i| PacketView {
                    pts: i as f64 * f,
                    dts: i as f64 * f,
                    dts_stated: true,
                    key: i % 30 == 0,
                    reference: true,
                    pos: i as i64,
                    unreferenced: None,
                    hidden: false,
                })
                .collect()
        };
        let plain = ipp(600);
        let mut hit = ipp(600);
        hit[590].pts += 4444.0;
        assert_eq!(stray_ids(&hit, &plain), vec![590]);
        let mut still = ipp(600);
        still[599].pts += 30.0;
        assert!(strays(&still, f).is_empty());
        // A time worked out for a picture with no slot open for it: the
        // last P of an encode joined to another in an `.avi`, handed the
        // file's end 6 s on. It stands.
        let g = 0.04;
        let recent: Vec<f64> = [147, 148].into_iter().chain((84..147).rev()).map(|k| k as f64 * g).collect();
        let after: Vec<f64> = (0..64).map(|k| (149 + k) as f64 * g).collect();
        assert_eq!(stray_at(12.0, Some(148.0 * g), true, g, &recent, &after), None);
        // The same with its slot open: put back there.
        let open: Vec<f64> = [149].into_iter().chain(151..213).map(|k| k as f64 * g).collect();
        let at = stray_at(12.0, Some(148.0 * g), true, g, &recent, &open);
        assert!(at.is_some_and(|at| (at - 150.0 * g).abs() < g / 4.0), "{at:?}");
        assert_eq!(stray_shown_at(12.0, 5.96, 6.0, 0.04), None);
        assert!(stray_shown_at(12.0, 5.96, 6.04, 0.04).is_some());
        // In the order a decoder hands the pictures back.
        assert!(is_stray_shown(4484.0, 40.0, 40.07));
        assert!(is_stray_shown(5.0, 40.0, 40.07));
        assert!(!is_stray_shown(40.03, 40.0, 40.07));
        // A hold, a clock that jumps on and one that goes back.
        assert!(!is_stray_shown(70.0, 40.0, 70.03));
        assert!(!is_stray_shown(5.0, 40.0, 5.03));
    }

    /// A screen recording that ends on one picture after a 23 s still: x264
    /// with `--bframes 16` drops the pictures that repeat (one in three
    /// here, a gap at each), and the last mini-GOP's B pictures, shown ahead
    /// of the still, are decoded after that last picture. Its time is the
    /// recording's: no gap among such pictures is the one damage leaves.
    #[test]
    fn the_last_picture_of_a_screen_recording_after_a_still_stands() {
        let ticks: [(i64, i64); 90] = [
        (498000, 498000), (507000, 504000), (513000, 507000), (516000, 513000), (522000, 516000),
        (525000, 522000), (531000, 525000), (534000, 531000), (540000, 534000), (621000, 540000),
        (579000, 543000), (549000, 549000), (552000, 552000), (558000, 558000), (561000, 561000),
        (567000, 567000), (570000, 570000), (576000, 576000), (585000, 579000), (588000, 585000),
        (594000, 588000), (597000, 594000), (603000, 597000), (606000, 603000), (612000, 606000),
        (615000, 612000), (696000, 615000), (657000, 621000), (624000, 624000), (630000, 630000),
        (633000, 633000), (639000, 639000), (642000, 642000), (648000, 648000), (651000, 651000),
        (660000, 657000), (666000, 660000), (669000, 666000), (675000, 669000), (678000, 675000),
        (684000, 678000), (687000, 684000), (693000, 687000), (774000, 693000), (732000, 696000),
        (702000, 702000), (705000, 705000), (711000, 711000), (714000, 714000), (720000, 720000),
        (723000, 723000), (729000, 729000), (738000, 732000), (741000, 738000), (747000, 741000),
        (750000, 747000), (756000, 750000), (759000, 756000), (765000, 759000), (768000, 765000),
        (849000, 768000), (810000, 774000), (777000, 777000), (783000, 783000), (786000, 786000),
        (792000, 792000), (795000, 795000), (801000, 801000), (804000, 804000), (813000, 810000),
        (819000, 813000), (822000, 819000), (828000, 822000), (831000, 828000), (837000, 831000),
        (840000, 837000), (846000, 840000), (2979000, 846000), (876000, 849000), (855000, 855000),
        (858000, 858000), (864000, 864000), (867000, 867000), (873000, 873000), (882000, 876000),
        (885000, 882000), (891000, 885000), (894000, 891000), (900000, 894000), (903000, 900000),
        ];
        let packets: Vec<PacketView> = ticks
            .iter()
            .enumerate()
            .map(|(i, &(pts, dts))| PacketView {
                pts: pts as f64 / 90000.0,
                dts: dts as f64 / 90000.0,
                dts_stated: true,
                key: i == 0,
                reference: true,
                pos: i as i64,
                unreferenced: None,
                hidden: false,
            })
            .collect();
        assert!(strays(&packets, 1.0 / 30.0).is_empty());
    }

    /// Two screen recordings joined with `cat`: the clock goes back to the
    /// second's start, next to a still. The first drops every third picture
    /// (a gap at each); the second opens on a still, or the first ends on
    /// one and a last picture. Every time is the recording's. A picture of
    /// the same shape hit by damage, its neighbours next to each other, is
    /// still put back.
    #[test]
    fn a_clock_that_goes_back_next_to_a_still_is_not_damage() {
        let f = 1.0 / 30.0;
        let view = |i: usize, t: f64| PacketView {
            pts: t,
            dts: t,
            dts_stated: true,
            key: i == 0,
            reference: true,
            pos: i as i64,
            unreferenced: None,
            hidden: false,
        };
        let first: Vec<f64> = (0..600).filter(|n| n % 3 != 1).map(|n| 1.4 + n as f64 * f).collect();
        for hold in [6.0, 8.0, 15.0, 40.0, 59.0] {
            // The second opens on a still.
            let mut ts = first.clone();
            ts.push(1.4);
            ts.extend((0..120).map(|n| 1.4 + hold + n as f64 * f));
            let packets: Vec<PacketView> = ts.iter().enumerate().map(|(i, &t)| view(i, t)).collect();
            assert!(strays(&packets, f).is_empty(), "opens on a still of {hold}");
            // The second opens with a B picture shown before a still, its
            // reference decoded ahead of it after the still.
            let mut ts = first.clone();
            ts.extend([1.4, 1.4 + hold + f, 1.4 + f]);
            ts.extend((2..120).map(|n| 1.4 + hold + n as f64 * f));
            let packets: Vec<PacketView> = ts.iter().enumerate().map(|(i, &t)| view(i, t)).collect();
            assert!(strays(&packets, f).is_empty(), "a B before a still of {hold}");
            // The first ends on a still and one last picture; and the same
            // with two B pictures decoded after that one, the second of them
            // the still.
            for b in [false, true] {
                let mut ts = first.clone();
                let end = first[first.len() - 1] + if b { 3.0 * f } else { 0.0 };
                ts.push(end + hold);
                if b {
                    ts.extend([end - 2.0 * f, end - f]);
                }
                ts.extend((0..300).map(|n| 1.4 + n as f64 * f));
                let packets: Vec<PacketView> = ts.iter().enumerate().map(|(i, &t)| view(i, t)).collect();
                assert!(strays(&packets, f).is_empty(), "ends on a still of {hold} ({b})");
            }
        }
        // Damage to one picture of the first, either way: put back.
        let clean: Vec<PacketView> = (0..600).map(|n| view(n, 1.4 + n as f64 * f)).collect();
        for d in [-35.0, -6.0, 6.0, 23.3] {
            let mut hit: Vec<PacketView> = (0..600).map(|n| view(n, 1.4 + n as f64 * f)).collect();
            hit[300].pts += d;
            hit[300].dts = hit[300].pts;
            assert_eq!(stray_ids(&hit, &clean), vec![300], "{d}");
        }
    }

    /// A slide show in Matroska: a picture every 70 s, with B pictures, and
    /// no decode time on the first three (libavformat gives none before it
    /// knows how far the stream reorders; the walk puts the shown time in).
    /// Its first P picture, decoded before the B shown ahead of it, is the
    /// recording's, not damage.
    #[test]
    fn a_slide_show_with_no_decode_times_at_its_head_keeps_its_times() {
        let shown = [0.0, 70.0, 140.0, 280.0, 210.0, 350.0, 420.0, 560.0, 490.0, 630.0, 770.0, 700.0];
        let dts = [None, None, None, Some(70.0), Some(140.0), Some(210.0), Some(280.0), Some(350.0),
            Some(420.0), Some(490.0), Some(560.0), Some(630.0)];
        let slides: Vec<PacketView> = shown
            .iter()
            .zip(dts)
            .enumerate()
            .map(|(i, (&pts, d))| PacketView {
                pts,
                dts: d.unwrap_or(pts),
                dts_stated: d.is_some(),
                key: i == 0,
                reference: true,
                pos: i as i64,
                unreferenced: None,
                hidden: false,
            })
            .collect();
        assert!(strays(&slides, 0.5).is_empty());
        // The same damage as above with its decode time hit is still found
        // where the decode times are stated.
        let mut both = ibbp(3000);
        both[1200].pts += 4444.0;
        both[1200].dts -= 11552.0;
        assert_eq!(strays(&both, 1.0 / 30.0).len(), 1);
    }

    /// A look back that stops on the pictures' clock goes past one picture
    /// whose time alone is damage, and stops where an ordinary clock or a
    /// clock that really jumps is past the stop.
    #[test]
    fn a_read_stopping_on_the_pictures_passes_over_one_damaged_time() {
        let ends = |times: &[f64]| {
            let mut stop = PastStop::default();
            times.iter().position(|&t| stop.ends(t, 10.0, t >= 10.0))
        };
        // Ordinary: the first picture past the stop.
        assert_eq!(ends(&[9.9, 9.96, 10.0, 10.04]), Some(2));
        // One damaged time 4444 s on, then the pictures go on in place.
        assert_eq!(ends(&[9.0, 4453.0, 9.04, 9.08, 10.0]), Some(4));
        // A clock that jumps on: stopped at the second picture past it.
        assert_eq!(ends(&[9.9, 100.0, 100.04]), Some(2));
        // Two damaged times in a row stop the read, as before.
        assert_eq!(ends(&[9.0, 4453.0, 4453.04]), Some(2));
        // Decode order: only stated times can put a picture out of place.
        assert!(decoded_in_place(None, Some(5.0), Some(1.0)));
        assert!(!decoded_in_place(Some(4.0), Some(5.0), Some(1.0)));
        assert!(decoded_in_place(Some(4.0), Some(5.0), Some(6.0)));
    }

    #[test]
    fn two_recordings_one_after_the_other_are_a_restart() {
        // 10 s, then a second recording from 0.5 s again, a GOP apart.
        let mut points: Vec<AccessPoint> =
            (0..20).map(|i| point(0.5 + i as f64 * 0.5, i * 100_000)).collect();
        points.extend((0..20).map(|i| point(0.5 + i as f64 * 0.5, 2_000_000 + i * 100_000)));
        assert_eq!(clock_restart(&by_time(points)), Some((2_000_000, 0.5, 10.0)));
    }

    #[test]
    fn an_overlap_shorter_than_a_second_is_a_restart() {
        // A second recording whose clock picks up half a second before the
        // first one's left off (the `cat` of two clips whose first is short).
        let mut points: Vec<AccessPoint> =
            (0..20).map(|i| point(0.5 + i as f64 * 0.5, i * 100_000)).collect();
        points.extend((0..20).map(|i| point(9.5 + i as f64 * 0.5, 2_000_000 + i * 100_000)));
        assert_eq!(clock_restart(&by_time(points)), Some((2_000_000, 9.5, 10.0)));
    }

    #[test]
    fn a_restart_unwrapped_into_a_leap_forward_is_a_restart() {
        // 2807 s in, then a clock near nought that libavformat moved on by 2^33.
        let wrap = (1u64 << 33) as f64 / 90_000.0;
        let mut points: Vec<AccessPoint> =
            (0..20).map(|i| point(2800.0 + i as f64 * 0.5, i * 100_000)).collect();
        points.extend((0..20).map(|i| point(wrap + i as f64 * 0.5, 2_000_000 + i * 100_000)));
        assert_eq!(clock_restart(&by_time(points)), Some((2_000_000, wrap, 2809.5)));
    }

    #[test]
    fn a_small_step_back_a_jump_forward_and_unknown_bytes_are_not() {
        // A clock that runs on, an entry point late or early by a frame.
        let points: Vec<AccessPoint> = (0..40)
            .map(|i| point(0.5 + i as f64 * 0.5 + if i == 20 { -0.04 } else { 0.0 }, i * 100_000))
            .collect();
        assert_eq!(clock_restart(&by_time(points)), None);
        // A second recording a hundred seconds on.
        let points: Vec<AccessPoint> = (0..40)
            .map(|i| point(if i < 20 { i as f64 } else { 100.0 + i as f64 }, i * 100_000))
            .collect();
        assert_eq!(clock_restart(&by_time(points)), None);
        // Going back where the byte is not known says nothing.
        let points = vec![point(0.0, 0), point(10.0, 100), point(0.5, -1), point(11.0, 300)];
        assert_eq!(clock_restart(&by_time(points)), None);
    }

    /// Two edits of a constant recording, three frames apart where they meet,
    /// and an empty edit between them: neither is a hold. One inside an edit
    /// still is.
    #[test]
    fn where_two_edits_meet_is_no_hold() {
        let fd = 0.04;
        let two = |gap: f64| -> Vec<f64> {
            let first = (0..25).map(|i| i as f64 * fd);
            let from = 24.0 * fd + gap;
            first.chain((0..66).map(|i| from + i as f64 * fd)).collect()
        };
        for gap in [0.12, 0.54] {
            let shown = two(gap);
            assert!(varies(&shown, fd));
            assert!(!varies(&closed_up(&shown, &[shown[25]]), fd));
            assert!(varies(&closed_up(&shown, &[shown[40]]), fd));
        }
    }

    #[test]
    fn repeated_holds_are_not_hidden_by_the_average() {
        let mut shown = vec![0.0];
        for i in 0..239 {
            shown.push(shown.last().unwrap() + if i % 3 == 2 { 0.08 } else { 0.04 });
        }
        assert!(varies(&shown, 319.0 / 6000.0));
    }

    #[test]
    fn rounded_ntsc_and_two_three_cadence_are_not_variable() {
        let ntsc: Vec<_> = (0..240).map(|i| (i as f64 * 1001.0 / 30.0).round() / 1000.0).collect();
        assert!(!varies(&ntsc, 1001.0 / 30000.0));
        let mut film = vec![0.0];
        for i in 0..239 {
            film.push(film.last().unwrap() + if i % 2 == 0 { 0.04 } else { 0.06 });
        }
        assert!(!varies(&film, 0.04));
    }

    #[test]
    fn fast_pictures_between_long_holds_still_vary() {
        // 30 a second for four seconds, then ten seconds held, twice: the
        // average is about 10.4, the typical gap a 30th, and one gap in 121
        // is long -- under the share a hold needs.
        let mut shown = vec![0.0];
        for _ in 0..2 {
            for _ in 0..120 {
                shown.push(shown.last().unwrap() + 1.0 / 30.0);
            }
            shown.push(shown.last().unwrap() + 10.0);
        }
        let average = shown.last().unwrap() / (shown.len() - 1) as f64;
        assert!(varies(&shown, average));
    }

    /// Entry points every `every` seconds from `from` to `to`.
    fn every(from: f64, to: f64, every: f64) -> Vec<f64> {
        let mut out = Vec::new();
        let mut t = from;
        while t < to {
            out.push(t);
            t += every;
        }
        out
    }

    /// What libavformat hands over for the main title of a DVD measured
    /// here: the probe's own half second of entry points, and the packet the
    /// duration estimate found by seeking to the far end. It reaches the end
    /// of the recording and holds nothing in between.
    #[test]
    fn the_probes_table_with_the_end_on_it_is_not_a_table() {
        let mut times = every(0.467, 5.0, 0.5005);
        times.push(5110.572);
        assert_eq!(times.len(), 11);
        let e = covers(&times, Some(5110.944)).unwrap_err().to_string();
        assert!(e.contains("no entry point in it"), "{e}");
    }

    /// A container that would not say how long it is: what the probe passed
    /// of a live-written Matroska (a key picture a second, the sound 2.5 s
    /// late) is evenly spaced and has no end to be short of.
    #[test]
    fn no_table_is_taken_where_the_length_is_not_known() {
        let e = covers(&[0.0, 1.0, 2.0], None).unwrap_err().to_string();
        assert!(e.contains("how long"), "{e}");
        assert!(covers(&every(0.0, 600.0, 5.0), None).is_err());
    }

    /// And without it: the table simply stops where the probe stopped.
    #[test]
    fn the_probes_table_on_its_own_stops_where_the_probe_did() {
        let times = every(0.467, 5.0, 0.5005);
        let e = covers(&times, Some(5110.944)).unwrap_err().to_string();
        assert!(e.contains("stops at"), "{e}");
    }

    /// A table a container kept, with the unevenness a real one has: an
    /// entry every five seconds, a stretch of nothing where the picture held
    /// still, and a last entry a spacing short of the end.
    #[test]
    fn a_table_the_container_kept_is_taken() {
        let mut times = every(0.0, 600.0, 5.0);
        times.retain(|&t| !(300.0..340.0).contains(&t));
        assert!(covers(&times, Some(603.0)).is_ok());
    }

    /// A recording shorter than the floors: every entry point it has sits in
    /// the first seconds because that is where the recording is.
    #[test]
    fn a_short_recording_is_not_measured_against_a_long_one() {
        assert!(covers(&every(0.0, 4.0, 0.5), Some(4.2)).is_ok());
    }

    /// But a short recording is measured against itself: a six-second
    /// Matroska whose probe passed two entry points in its first half second
    /// is not covered by them, however short of the ten-second floor it is.
    #[test]
    fn a_short_recordings_probe_is_not_its_table() {
        let e = covers(&[0.0, 0.4], Some(6.011)).unwrap_err().to_string();
        assert!(e.contains("stops at"), "{e}");
        // A short recording whose table does reach it is still taken.
        assert!(covers(&[0.0, 2.0, 4.0], Some(6.011)).is_ok());
    }

    /// One entry and nothing else is the probe's table however short the
    /// recording is. It used to be taken, because a single entry leaves no
    /// gap to measure and the end's floor is ten seconds -- so every
    /// recording shorter than that passed on the strength of its first
    /// picture. An eight-second WebM measured here has eight entry points
    /// and offered one.
    #[test]
    fn one_entry_is_not_a_table_however_short_the_recording() {
        let e = covers(&[0.0], Some(4.2)).unwrap_err().to_string();
        assert!(e.contains("one entry"), "{e}");
        assert!(covers(&[0.0], None).is_err());
    }

    /// A picture packet with no position goes with the picture packet before
    /// it, not with a packet of sound read in between; and the read of the
    /// picture track runs on past `hi` until a picture packet stands there.
    #[test]
    fn stretch_read_places_fields_with_their_frame() {
        let mut r = StretchRead::new(100, 1000);
        assert_eq!(r.place(true, 900), Some(900));
        // sound from after the seam, handed over first
        assert_eq!(r.place(false, 1010), Some(1010));
        // the second field of the frame at 900
        assert_eq!(r.place(true, -1), Some(900));
        // the next stretch's first picture: the read is over
        assert_eq!(r.place(true, 1020), None);
        assert_eq!(r.place(true, -1), None);
        // another track gives up a tail's length past the seam
        let mut r = StretchRead::new(100, 1000);
        assert!(r.place(false, 1000 + TAIL_BYTES as i64 - 1).is_some());
        assert_eq!(r.place(false, 1000 + TAIL_BYTES as i64), None);
    }

    fn flagged_packet(pos: isize, corrupt: bool) -> ff::Packet {
        let mut p = ff::Packet::empty();
        p.set_position(pos);
        if corrupt {
            p.set_flags(ff::packet::Flags::CORRUPT);
        }
        p
    }

    /// The flag is on the picture in front of the stream packet that was cut
    /// short (the parser stamps a picture with the flags of the packet it is
    /// reading when it hands it over), so the picture AFTER a corrupt one is
    /// passed over, with everything the parser makes of the same stream
    /// packet, until a packet that begins elsewhere. The flagged picture
    /// itself is whole and kept: left out, a stretch ended half a frame early.
    #[test]
    fn cut_short_takes_the_whole_packet() {
        let packet = flagged_packet;
        let mut c = CutShort::default();
        assert!(!c.cut_short(&packet(500, false), 500));
        // a whole frame: its first field, then its second, flagged because
        // the stream packet after it is cut short
        assert!(!c.cut_short(&packet(600, false), 600));
        assert!(!c.cut_short(&packet(-1, true), 600));
        // the stream packet cut short, and what the parser makes of the rest
        // of it: no position, or the same one
        assert!(c.cut_short(&packet(700, false), 700));
        assert!(c.cut_short(&packet(-1, false), 700));
        assert!(c.cut_short(&packet(700, false), 700));
        // a packet that begins somewhere else is whole again
        assert!(!c.cut_short(&packet(800, false), 800));
        assert!(!c.cut_short(&packet(-1, false), 800));
    }

    /// A reference picture sent ahead of the pictures shown before it, of
    /// which only the first field arrived before the seam: nothing marks it
    /// (the flag is on the field before), and counted it put a stretch's end
    /// two and a half to three frames past the last picture that decodes.
    #[test]
    fn a_lone_field_after_the_flag_is_cut_short() {
        let packet = flagged_packet;
        let mut c = CutShort::default();
        // B, then P with its second field flagged
        assert!(!c.cut_short(&packet(500, false), 500));
        assert!(!c.cut_short(&packet(-1, false), 500));
        assert!(!c.cut_short(&packet(600, false), 600));
        assert!(!c.cut_short(&packet(-1, true), 600));
        // the key picture's first field, and the read is over
        assert!(c.cut_short(&packet(700, false), 700));
    }

    /// Where a walked stretch's points stop being usable: at the first
    /// picture cut short; and what the last key picture's own leading
    /// pictures are.
    #[test]
    fn fragments_begin_where_the_recorder_cut_off() {
        // I, its two leading B, a P, then a key picture cut short
        let mut f = Fragments::default();
        f.feed(false, true, 100, Some(10.0));
        f.feed(false, false, 100, Some(10.0167));
        f.feed(false, false, 150, Some(9.9));
        f.feed(false, false, 170, Some(9.95));
        f.feed(false, false, 200, Some(10.2));
        f.feed(true, true, 400, Some(10.4));
        assert_eq!(f.broken_from, Some(400));
        assert_eq!(f.last_key, Some(LastKey { at: 100, time: 10.0, lead: 9.9 }));
        // what the parser makes of the rest of it changes nothing
        f.feed(true, false, 400, Some(10.7));
        assert_eq!(f.broken_from, Some(400));

        // a whole key picture, then a fragment stamped before it: not one of
        // its leading pictures
        let mut f = Fragments::default();
        f.feed(false, true, 300, Some(10.5));
        f.feed(true, false, 400, Some(10.4));
        assert_eq!(f.broken_from, Some(400));
        assert_eq!(f.last_key, Some(LastKey { at: 300, time: 10.5, lead: 10.5 }));

        // a key picture's second field is not a key picture of its own
        let mut f = Fragments::default();
        f.feed(false, true, 300, Some(10.5));
        f.feed(false, true, 300, Some(10.5167));
        f.feed(false, false, 350, Some(10.4));
        assert_eq!(f.last_key, Some(LastKey { at: 300, time: 10.5, lead: 10.4 }));

        // damage inside the stretch, with whole pictures after it, is not
        // where the recorder stopped
        let mut f = Fragments::default();
        f.feed(false, true, 100, Some(10.0));
        f.feed(true, false, 200, Some(10.1));
        f.feed(false, false, 300, Some(10.2));
        assert_eq!(f.broken_from, None);
        // nothing cut short, and no key picture read
        let mut f = Fragments::default();
        f.feed(false, false, 100, Some(10.0));
        assert_eq!(f.broken_from, None);
        assert_eq!(f.last_key, None);
    }

    /// A picture whose own stream packet is flagged as well, with both
    /// fields there (the second half a frame on, like a whole frame's): what
    /// is cut short is still the picture after the first flag, both of its
    /// fields. Header rules cannot tell it from a damaged one, so it stays
    /// out -- a stretch ends one picture early rather than on a fragment.
    #[test]
    fn a_flagged_picture_with_both_fields_after_the_flag_is_cut_short() {
        let packet = flagged_packet;
        let mut c = CutShort::default();
        assert!(!c.cut_short(&packet(600, false), 600));
        assert!(!c.cut_short(&packet(-1, true), 600));
        // key picture, first field flagged too, second field half a frame on
        assert!(c.cut_short(&packet(700, true), 700));
        assert!(c.cut_short(&packet(-1, false), 700));
        // the next stretch's first picture would begin elsewhere and is whole
        assert!(!c.cut_short(&packet(900, false), 900));
    }

    /// How far the sound runs on past the pictures, in a recording whose
    /// container says no length.
    #[test]
    fn a_wrong_stamp_is_not_the_end_of_the_sound() {
        let ends = |steps: &[(f64, f64)], pictures: f64| {
            let mut runs = SoundRuns::default();
            for &(from, to) in steps {
                let n = ((to - from) / 0.02).round().max(1.0) as usize;
                for k in 0..n {
                    let at = from + k as f64 * 0.02;
                    runs.see(at, at + 0.02);
                }
            }
            (runs.end_past(pictures) * 100.0).round() / 100.0
        };
        // Runs on, begins late, is over before the pictures, is not there.
        assert_eq!(ends(&[(0.0, 40.0)], 25.0), 40.0);
        assert_eq!(ends(&[(7.0, 31.0)], 24.0), 31.0);
        assert_eq!(ends(&[(0.0, 10.0)], 25.0), 25.0);
        assert_eq!(ends(&[], 25.0), 25.0);
        // A pause after the pictures, short and long.
        assert_eq!(ends(&[(0.0, 26.0), (30.0, 31.0)], 25.0), 31.0);
        assert_eq!(ends(&[(0.0, 26.0), (600.0, 660.0)], 25.0), 660.0);
        // The last packet hours on, or back at nought; one on the way.
        assert_eq!(ends(&[(0.0, 40.0), (9000.0, 9000.02)], 25.0), 40.0);
        assert_eq!(ends(&[(0.0, 40.0), (0.0, 0.02)], 25.0), 40.0);
        assert_eq!(ends(&[(0.0, 30.0), (9000.0, 9000.02), (30.02, 40.0)], 25.0), 40.0);
        assert_eq!(ends(&[(9000.0, 9000.02), (0.02, 40.0)], 25.0), 40.0);
        // A few words now and then after the pictures, the last of them too.
        assert_eq!(ends(&[(0.0, 26.0), (40.0, 45.0), (60.0, 62.0)], 25.0), 62.0);
        assert_eq!(ends(&[(0.0, 26.0), (300.0, 301.0), (320.0, 322.0)], 25.0), 322.0);
        assert_eq!(ends(&[(0.0, 26.0), (40.0, 40.02)], 25.0), 26.0);
        // The last cluster hours on, with every block in it.
        assert_eq!(ends(&[(0.0, 35.0), (9035.0, 9040.0)], 25.0), 35.0);
    }
}
