use super::codebase::{self, is_test_path, line_count};
use super::layout::{self, Rect};
use super::spec::{self, ChartKind, TreeNode, ValueFormat};

fn leaf(name: &str, value: f64, heat: f64) -> TreeNode {
    TreeNode {
        name: name.into(),
        value: Some(value),
        heat: Some(heat),
        ..TreeNode::default()
    }
}

fn dir(name: &str, children: Vec<TreeNode>) -> TreeNode {
    TreeNode {
        name: name.into(),
        children,
        ..TreeNode::default()
    }
}

#[test]
fn stacked_area_fence_parses_with_markers() {
    let spec = spec::parse(
        r#"{"type":"area","title":"Share of turns","percent":true,
            "x":["Sep 20","Sep 22","Sep 24"],
            "series":[{"name":"Opus 5.5","values":[0,30,51]},
                      {"name":"Other","values":[100,70,null]}],
            "markers":[{"x":"Sep 22","label":"Opus 5.5 ships"}]}"#,
    )
    .expect("valid area chart");
    assert_eq!(spec.title.as_deref(), Some("Share of turns"));
    let ChartKind::Area(area) = spec.kind else {
        panic!("expected an area chart, got {:?}", spec.kind)
    };
    assert!(area.percent);
    assert_eq!(area.series[1].values[2], None);
    assert_eq!(area.markers.len(), 1);
}

#[test]
fn a_bar_chart_may_give_one_measure_flat() {
    let spec = spec::parse(
        r#"{"type":"bar","title":"A Codex turn runs about twice as long as a Claude turn",
            "categories":["Claude","Codex","Gemini","Local"],
            "values":[41,83,57,29],"labels":["41 s","83 s","57 s","29 s"]}"#,
    )
    .expect("a flat single-measure bar chart draws");
    let ChartKind::Bar(bar) = spec.kind else {
        panic!("expected a bar chart, got {:?}", spec.kind)
    };
    assert_eq!(bar.series.len(), 1);
    assert_eq!(bar.series[0].values[1], Some(83.0));
    assert_eq!(bar.series[0].labels[3], "29 s");
    assert!(
        spec::parse(r#"{"type":"bar","categories":["a"]}"#).is_err(),
        "a bar chart with no values is still rejected"
    );
}

#[test]
fn mismatched_series_length_is_reported_not_drawn() {
    let error =
        spec::parse(r#"{"type":"line","x":["a","b"],"series":[{"name":"s","values":[1]}]}"#)
            .expect_err("a short series must be rejected");
    assert!(error.contains("\"s\" has 1 values for 2"), "{error}");
    assert!(
        spec::parse("{\"type\":\"pie\"}").is_err(),
        "unknown types are errors"
    );
    assert!(spec::parse("not json").is_err());
}

#[test]
fn heatmap_rows_must_match_labels() {
    let ok = r#"{"type":"heatmap","rows":["Mon","Tue"],"columns":["12a","1a"],
                 "values":[[1,2],[3,null]]}"#;
    assert!(spec::parse(ok).is_ok());
    let ragged = r#"{"type":"heatmap","rows":["Mon","Tue"],"columns":["12a","1a"],
                     "values":[[1,2],[3]]}"#;
    assert!(spec::parse(ragged).is_err());
}

#[test]
fn codebase_fence_defaults_to_sixty_days() {
    let spec = spec::parse(r#"{"type":"codebase"}"#).unwrap();
    let ChartKind::Codebase(codebase) = spec.kind else {
        panic!("expected codebase")
    };
    assert_eq!(codebase.days, 60);
    assert_eq!(codebase.path, None);
    assert!(spec::parse(r#"{"type":"codebase","days":0}"#).is_err());
}

#[test]
fn squarify_fills_the_area_without_overlap() {
    let values = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
    let area = Rect::new(0.0, 0.0, 600.0, 400.0);
    let rects = layout::squarify(&values, area);
    let covered: f32 = rects.iter().map(|r| r.w * r.h).sum();
    assert!((covered - 240_000.0).abs() < 1.0, "covered {covered}");
    for (i, a) in rects.iter().enumerate() {
        assert!(a.x >= -0.01 && a.y >= -0.01, "{a:?} starts outside");
        assert!(
            a.x + a.w <= 600.01 && a.y + a.h <= 400.01,
            "{a:?} ends outside"
        );
        for b in &rects[i + 1..] {
            let overlap_w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
            let overlap_h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
            assert!(
                overlap_w <= 0.01 || overlap_h <= 0.01,
                "{a:?} overlaps {b:?}"
            );
        }
    }
    // Area is proportional to value.
    let ratio = (rects[0].w * rects[0].h) / (rects[6].w * rects[6].h);
    assert!((ratio - 6.0).abs() < 0.01, "ratio {ratio}");
}

#[test]
fn nested_tiles_carry_paths_and_hit_prefers_files() {
    let root = dir(
        "repo",
        vec![
            dir(
                "src",
                vec![leaf("main.rs", 300.0, 9.0), leaf("lib.rs", 100.0, 1.0)],
            ),
            leaf("README.md", 100.0, 0.0),
            leaf("empty.rs", 0.0, 0.0),
        ],
    );
    let tiles = layout::nest(&root, Rect::new(0.0, 0.0, 500.0, 300.0));
    let paths: Vec<String> = tiles.iter().map(|t| t.path.join("/")).collect();
    assert!(paths.contains(&"src/main.rs".to_owned()), "{paths:?}");
    assert!(
        !paths.contains(&"empty.rs".to_owned()),
        "zero-size leaves are skipped"
    );
    let main = tiles.iter().find(|t| t.name == "main.rs").unwrap();
    let (cx, cy) = (
        main.rect.x + main.rect.w / 2.0,
        main.rect.y + main.rect.h / 2.0,
    );
    let hit = layout::hit(&tiles, cx, cy).expect("a tile under main.rs");
    assert_eq!(
        tiles[hit].name, "main.rs",
        "the file wins over its directory"
    );
    assert_eq!(tiles[hit].heat, 9.0);
}

#[test]
fn hiding_tests_drops_emptied_directories() {
    let mut test_leaf = leaf("a.test.ts", 5.0, 0.0);
    test_leaf.test = true;
    let root = dir(
        "repo",
        vec![
            dir("tests", vec![test_leaf]),
            dir("src", vec![leaf("a.ts", 5.0, 0.0)]),
        ],
    );
    let kept = root.without_tests().unwrap();
    assert_eq!(kept.children.len(), 1);
    assert_eq!(kept.children[0].name, "src");
    assert_eq!(kept.total(), 5.0);
}

#[test]
fn percent_stacks_reach_one_hundred() {
    let bands = layout::stack(
        &[vec![Some(1.0), Some(0.0)], vec![Some(3.0), None]],
        true,
        true,
    );
    assert_eq!(bands[0][0], (0.0, 25.0));
    assert_eq!(bands[1][0], (25.0, 100.0));
    // A column with no data stays at zero instead of dividing by zero.
    assert_eq!(bands[1][1], (0.0, 0.0));
    let unstacked = layout::stack(&[vec![Some(2.0)], vec![Some(5.0)]], false, false);
    assert_eq!(unstacked[1][0], (0.0, 5.0));
}

#[test]
fn axes_and_numbers_read_like_the_reference() {
    assert_eq!(layout::nice_axis(87.0, 4), (100.0, 25.0));
    assert_eq!(layout::nice_axis(0.0, 4), (1.0, 0.25));
    assert_eq!(layout::compact(1_360_000.0), "1.36M");
    assert_eq!(layout::compact(24_000_000.0), "24.0M");
    assert_eq!(layout::compact(85_000.0), "85.0k");
    assert_eq!(layout::group_thousands(11_247), "11,247");
    assert_eq!(layout::format_value(41.0, ValueFormat::Percent), "41%");
    assert_eq!(layout::format_value(90.0, ValueFormat::Duration), "1.5 min");
    assert_eq!(layout::label_indices(10, 4), vec![0, 3, 6, 9]);
    assert_eq!(layout::heat_t(0.0, 68.0), 0.0);
    assert_eq!(layout::heat_t(68.0, 68.0), 1.0);
}

#[test]
fn test_paths_follow_common_conventions() {
    for path in [
        "apps/server/src/auth/SessionStore.test.ts",
        "src/foo.spec.tsx",
        "crates/ui/src/charts/tests.rs",
        "tests/live.rs",
        "pkg/server_test.go",
        "test_utils.py",
        "web/__tests__/x.js",
    ] {
        assert!(is_test_path(path), "{path} is a test");
    }
    for path in [
        "src/latest.rs",
        "apps/web/src/contest.ts",
        "testing/README.md",
    ] {
        assert!(!is_test_path(path), "{path} is not a test");
    }
}

#[test]
fn line_counts_include_an_unterminated_last_line() {
    assert_eq!(line_count(b""), 0);
    assert_eq!(line_count(b"a\nb\n"), 2);
    assert_eq!(line_count(b"a\nb"), 2);
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

#[test]
fn codebase_scan_measures_lines_tests_and_churn() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n// two\n").unwrap();
    std::fs::write(root.join("src/main.test.ts"), "a\nb\nc\n").unwrap();
    std::fs::write(root.join("notes.md"), "not source\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "one"]);
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n// two\n// three\n").unwrap();
    git(root, &["commit", "-qam", "two"]);

    let map = codebase::scan(root, 60, &[]).expect("scan succeeds");
    assert_eq!(map.files, 2, "markdown is not a source extension");
    assert_eq!(map.lines, 6);
    assert_eq!(map.test_lines, 3);
    assert_eq!(map.edits, 3, "main.rs twice, the test once");
    let src = map.tree.descend(&["src".into()]).expect("src directory");
    let main = src.children.iter().find(|c| c.name == "main.rs").unwrap();
    assert_eq!(main.heat, Some(2.0));
    assert_eq!(main.value, Some(3.0));

    let only_md = codebase::scan(root, 60, &["md".into()]).unwrap();
    assert_eq!(only_md.files, 1);
}

#[test]
fn codebase_paths_stay_inside_the_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let inner = tmp.path().join("repo");
    std::fs::create_dir_all(inner.join("src")).unwrap();
    let root = inner.to_str().unwrap();
    assert!(codebase::resolve_dir(root, Some("src")).is_ok());
    assert!(codebase::resolve_dir(root, None).is_ok());
    let escape = codebase::resolve_dir(root, Some("..")).expect_err("parent is outside");
    assert!(escape.contains("inside"), "{escape}");
    assert!(codebase::resolve_dir("", None).is_err());
}
