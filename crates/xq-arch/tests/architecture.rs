//! 架构守护测试：零依赖核心、workspace 无依赖环、源码不使用 `unsafe`。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use cargo_metadata::{Metadata, MetadataCommand, Package};

/// workspace 根目录（`crates/xq-arch` 的上两级）。
fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("xq-arch 位于 crates/ 下")
        .to_path_buf()
}

/// 读取 workspace 元数据；`no_deps` 只解析成员清单，不需要联网或依赖图。
fn workspace_metadata() -> Metadata {
    MetadataCommand::new()
        .current_dir(workspace_root())
        .no_deps()
        .exec()
        .expect("读取 workspace 元数据失败")
}

fn workspace_packages(metadata: &Metadata) -> impl Iterator<Item = &Package> {
    metadata
        .packages
        .iter()
        .filter(|package| metadata.workspace_members.contains(&package.id))
}

fn member<'a>(metadata: &'a Metadata, name: &str) -> &'a Package {
    workspace_packages(metadata)
        .find(|package| package.name.as_str() == name)
        .unwrap_or_else(|| panic!("workspace 缺少成员 `{name}`"))
}

/// 包声明的全部依赖名（含 dev 与 build）。
fn dependency_names(package: &Package) -> Vec<&str> {
    package
        .dependencies
        .iter()
        .map(|dependency| dependency.name.as_str())
        .collect()
}

#[test]
fn xq_core_has_no_dependencies() {
    let metadata = workspace_metadata();
    let core = member(&metadata, "xq-core");
    let deps = dependency_names(core);
    assert!(
        core.dependencies.is_empty(),
        "xq-core 必须是零第三方依赖的纯标准库 crate，实际依赖：{deps:?}"
    );
}

/// 在成员依赖图上做 DFS 找环；返回环上的节点序列（首尾相同）。
fn find_cycle(graph: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Unvisited,
        Visiting,
        Done,
    }

    fn visit(
        node: &str,
        graph: &BTreeMap<String, Vec<String>>,
        marks: &mut BTreeMap<String, Mark>,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        marks.insert(node.to_owned(), Mark::Visiting);
        path.push(node.to_owned());

        if let Some(children) = graph.get(node) {
            for child in children {
                match marks.get(child).copied().unwrap_or(Mark::Unvisited) {
                    Mark::Visiting => {
                        let mut cycle = path.clone();
                        cycle.push(child.clone());
                        return Some(cycle);
                    }
                    Mark::Unvisited => {
                        if let Some(cycle) = visit(child, graph, marks, path) {
                            return Some(cycle);
                        }
                    }
                    Mark::Done => {}
                }
            }
        }

        path.pop();
        marks.insert(node.to_owned(), Mark::Done);
        None
    }

    let mut marks: BTreeMap<String, Mark> = graph
        .keys()
        .map(|name| (name.clone(), Mark::Unvisited))
        .collect();

    for node in graph.keys() {
        if marks.get(node).copied() == Some(Mark::Unvisited)
            && let Some(cycle) = visit(node, graph, &mut marks, &mut Vec::new())
        {
            return Some(cycle);
        }
    }
    None
}

#[test]
fn workspace_members_form_a_dag() {
    let metadata = workspace_metadata();
    let member_names: BTreeSet<String> = workspace_packages(&metadata)
        .map(|package| package.name.as_str().to_owned())
        .collect();

    let graph: BTreeMap<String, Vec<String>> = workspace_packages(&metadata)
        .map(|package| {
            let deps = dependency_names(package)
                .into_iter()
                .filter(|name| member_names.contains(*name))
                .map(str::to_owned)
                .collect();
            (package.name.as_str().to_owned(), deps)
        })
        .collect();

    assert_eq!(graph.len(), member_names.len(), "依赖图必须覆盖全部成员");
    if let Some(cycle) = find_cycle(&graph) {
        panic!("workspace 成员间存在依赖环：{}", cycle.join(" -> "));
    }
}

#[test]
fn xq_session_does_not_depend_on_ai_ui_net_or_hub() {
    let metadata = workspace_metadata();
    let deps = dependency_names(member(&metadata, "xq-session"));
    for forbidden in ["xq-ai", "xq-gui", "xq-tui", "xq-net", "xq-hub"] {
        assert!(
            !deps.contains(&forbidden),
            "xq-session 不应依赖 `{forbidden}`，实际依赖：{deps:?}"
        );
    }
}

/// 断言某成员的全部依赖都落在白名单内。
fn assert_dependencies_within(crate_name: &str, allowed: &[&str]) {
    let metadata = workspace_metadata();
    let deps = dependency_names(member(&metadata, crate_name));
    for dep in &deps {
        assert!(
            allowed.contains(dep),
            "`{crate_name}` 不应依赖 `{dep}`，允许的依赖：{allowed:?}，实际依赖：{deps:?}"
        );
    }
}

#[test]
fn xq_gui_depends_only_on_play_core_identity_and_ui_stack() {
    assert_dependencies_within(
        "xq-gui",
        &[
            "directories",
            "eframe",
            "egui",
            // 仅用于本地落子音效合成，不引入音频资源或联网能力。
            "rodio",
            // 仅用于本地恢复点等界面侧持久化，不参与对局规则或联网。
            "serde",
            "serde_json",
            // 仅在构建期写入 Windows 图标资源，不参与运行时逻辑。
            "winresource",
            "xq-core",
            "xq-identity",
            "xq-play",
        ],
    );
}

#[test]
fn xq_tui_depends_only_on_play_core_and_terminal_stack() {
    assert_dependencies_within("xq-tui", &["crossterm", "ratatui", "xq-core", "xq-play"]);
}

fn collect_rs_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let dir_display = dir.display();
    for entry in
        fs::read_dir(dir).unwrap_or_else(|err| panic!("读取目录 `{dir_display}` 失败：{err}"))
    {
        let path = entry.expect("读取目录项失败").path();
        if path.is_dir() {
            collect_rs_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// 扫描 crate 源码，断言非注释行中不出现 `unsafe` 关键字。
fn assert_no_unsafe_keyword(crate_name: &str) {
    let src = workspace_root().join("crates").join(crate_name).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    assert!(!files.is_empty(), "`{crate_name}` 未找到任何 .rs 源文件");
    files.sort();

    for file in files {
        let path = file.display();
        let text =
            fs::read_to_string(&file).unwrap_or_else(|err| panic!("读取 `{path}` 失败：{err}"));
        for (index, line) in text.lines().enumerate() {
            let code = line.trim_start();
            // 简单启发式：忽略行注释与文档注释。
            if code.starts_with("//") {
                continue;
            }
            assert!(
                !code.contains("unsafe "),
                "`{path}` 第 {} 行出现 `unsafe` 关键字：{line}",
                index + 1
            );
        }
    }
}

#[test]
fn core_and_net_sources_avoid_unsafe() {
    assert_no_unsafe_keyword("xq-core");
    assert_no_unsafe_keyword("xq-net");
}

/// 扫描 crate 源码，断言非注释行中不引用被禁止的模块路径。
fn assert_no_forbidden_module_refs(crate_name: &str, forbidden: &[&str]) {
    let src = workspace_root().join("crates").join(crate_name).join("src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    assert!(!files.is_empty(), "`{crate_name}` 未找到任何 .rs 源文件");
    files.sort();

    for file in files {
        let path = file.display();
        let text =
            fs::read_to_string(&file).unwrap_or_else(|err| panic!("读取 `{path}` 失败：{err}"));
        for (index, line) in text.lines().enumerate() {
            let code = line.trim_start();
            // 简单启发式：忽略行注释与文档注释。
            if code.starts_with("//") {
                continue;
            }
            for &module in forbidden {
                assert!(
                    !line.contains(module),
                    "`{path}` 第 {} 行引用了禁止的模块 `{module}`：{line}",
                    index + 1
                );
            }
        }
    }
}

#[test]
fn ui_sources_do_not_reference_network_engine_hub_or_session() {
    let forbidden = ["xq_net::", "xq_ai::", "xq_hub::", "xq_session::"];
    assert_no_forbidden_module_refs("xq-gui", &forbidden);
    assert_no_forbidden_module_refs("xq-tui", &forbidden);
}
