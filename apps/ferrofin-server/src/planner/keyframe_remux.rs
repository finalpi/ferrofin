//! A restarted HLS muxer counts intervals from the new seek position.
//! For indexed VOD keep the playlist's original keyframe grid instead.

use super::{EncodingJobInfo, push_split, seconds_from_ticks};

// Leave headroom for the other arguments and the environment.
const MAX_CUT_LIST_BYTES: usize = if cfg!(windows) { 24_000 } else { 110_000 };

pub(super) struct RemuxCuts {
    index: i32,
    times: String,
}

impl RemuxCuts {
    pub(super) fn compatible(state: &EncodingJobInfo, container: &str) -> bool {
        // The MP4 init file is written before the first packet. Some copied
        // codecs (e.g. E-AC-3) need that packet to construct their headers.
        let audio = state.audio_stream.as_ref();
        if audio.is_some_and(|stream| stream.is_external) {
            return false;
        }
        if super::segment_extension_without_dot(container) == "ts" {
            return true;
        }
        let codec = if EncodingJobInfo::is_copy_codec(state.output_audio_codec.as_deref()) {
            audio.and_then(|stream| stream.codec.as_deref())
        } else {
            state.output_audio_codec.as_deref()
        };
        audio.is_none() || codec.is_some_and(|s| s.eq_ignore_ascii_case("aac"))
    }

    pub(super) fn from_playlist(first: i64, starts: &[i64], index: i32, seek: i64) -> Option<Self> {
        let remaining = starts.get(usize::try_from(index).ok()?..)?;
        let (&start, subsequent) = remaining.split_first()?;
        if start != seek || first < 0 || seek < 0 {
            return None;
        }
        // FFmpeg 6+ measures segment_times from its first video packet.
        // Even the first packet of segment zero need not be at PTS zero.
        let origin = if index == 0 { first } else { start };
        let mut times = String::new();
        let mut previous = origin;
        for &boundary in subsequent {
            if boundary <= previous {
                return None;
            }
            if !times.is_empty() {
                times.push(',');
            }
            times.push_str(&seconds_from_ticks(boundary - origin));
            if times.len() > MAX_CUT_LIST_BYTES {
                return None;
            }
            previous = boundary;
        }
        Some(Self { index, times })
    }

    pub(super) fn append_args(
        &self,
        args: &mut Vec<String>,
        dir: &str,
        stem: &str,
        ext: &str,
        seek: Option<i64>,
    ) {
        if let Some(ticks) = seek {
            push_split(args, "-copypriorss 0 -output_ts_offset");
            args.push(seconds_from_ticks(ticks));
        }
        push_split(args, "-f segment -segment_start_number");
        args.push(self.index.to_string());
        if ext == "mp4" {
            push_split(args, "-segment_format mp4 -segment_format_options");
            args.push("movflags=+frag_custom+dash+frag_discont+skip_sidx+negative_cts_offsets:avoid_negative_ts=disabled".to_owned());
            args.push("-segment_header_filename".to_owned());
            args.push(format!("{dir}/{stem}-1.{ext}"));
        } else {
            push_split(
                args,
                "-segment_format mpegts -segment_format_options avoid_negative_ts=disabled",
            );
        }
        if self.times.is_empty() {
            // A seek into the final segment has no more boundaries.
            push_split(args, "-segment_time 86400");
        } else {
            push_split(args, "-segment_time_delta 0.001 -segment_times");
            args.push(self.times.clone());
        }
        // The segment muxer has no temp_file flag. Its flat list signals
        // completed files to TokioSegmentTranscoder for atomic publication.
        push_split(args, "-segment_list_type flat -segment_list pipe:1");
        args.push(format!("{dir}/{stem}%d.{ext}.tmp"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_preserves_the_absolute_keyframes_of_an_irregular_gop() {
        let starts = [0, 515_100_000, 555_970_000, 633_550_000, 694_440_000];
        let first = RemuxCuts::from_playlist(1_250_000, &starts, 0, 0).unwrap();
        assert_eq!(first.times, "51.385,55.472,63.23,69.319");
        let restart = RemuxCuts::from_playlist(1_250_000, &starts, 1, starts[1]).unwrap();
        assert_eq!(restart.times, "4.087,11.845,17.934");
        assert!(RemuxCuts::from_playlist(0, &starts, 1, 60_000_000).is_none());
        assert!(RemuxCuts::from_playlist(0, &starts, -1, 0).is_none());
        assert!(RemuxCuts::from_playlist(0, &starts, 5, 0).is_none());
        let last = RemuxCuts::from_playlist(0, &starts, 4, starts[4]).unwrap();
        assert!(last.times.is_empty());
    }
}
