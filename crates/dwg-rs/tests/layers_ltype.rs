use std::path::{Path, PathBuf};

fn sample_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

#[test]
fn layer_ltype_handles_match_reference() {
    let path = sample_dir().join("AC-02-D_t8.dwg");
    if !path.exists() {
        eprintln!("跳过：{} 不存在", path.display());
        return;
    }
    let data = std::fs::read(&path).unwrap();
    let scene = dwg_rs::scene::Scene::decode(&data).unwrap();
    let layers = &scene.data.layers;
    assert_eq!(layers.len(), 1_354);
    // 参考实现中 0/ASHADE/A-Anno-Dims 等图层的 lineType 均为 CONTINUOUS(21)。
    assert_eq!(layers[&6].ltype, 21);
    assert_eq!(layers[&29].ltype, 21);
    assert_eq!(layers[&49].ltype, 21);
    // LTYPE 精确图案：DOTE 句柄 135 的 dash 数组。
    let dot = scene.linetypes.get(&135).expect("DOTE linetype");
    assert_eq!(dot.pattern.as_deref(), Some(&[2.0, -0.2, 0.02, -0.2][..]));
    assert!(scene.linetypes.get(&21).map(|l| l.pattern.is_none()).unwrap_or(false));
    assert_eq!(scene.linetypes.len(), 201);
    let dash = scene.linetypes.get(&726).expect("DASH linetype");
    assert_eq!(dash.pattern.as_deref(), Some(&[0.25, -0.1][..]));
    let hidden = scene.linetypes.get(&251_684).expect("HIDDEN linetype");
    assert_eq!(hidden.pattern.as_deref(), Some(&[6.35, -3.175][..]));
    let _ = Path::new("");
}
