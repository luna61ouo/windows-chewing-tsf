use roxmltree::Document;
#[cfg(target_arch = "x86")]
use scoped_error::Frame;
use scoped_error::{expect_error, impl_context_error};

#[derive(Debug)]
pub(crate) struct Release {
    pub(crate) version: String,
    pub(crate) channel: String,
    pub(crate) url: String,
    /// Direct installer download (optional) and its SHA-256 in hex.
    pub(crate) msi: String,
    pub(crate) sha256: String,
    /// What changed, one item per line (optional).
    pub(crate) notes: String,
}

// Mixed-input fork: check our own release list, so the tray never offers the official
// build (it would replace this one and drop mixed input).
const RELEASES: &str =
    "https://raw.githubusercontent.com/luna61ouo/windows-chewing-tsf/main/luna-releases.xml";

pub(crate) fn fetch_releases() -> Result<Vec<Release>, FetchReleasesError> {
    #[cfg(target_arch = "x86")]
    return Err(FetchReleasesError::from((
        "ureq is not available on i686".into(),
        Frame::from("Failed to download release metadata"),
    )));

    #[cfg(not(target_arch = "x86"))]
    expect_error("Failed to download release metadata", || {
        // The program being typed in waits for this.
        let wait = Some(std::time::Duration::from_secs(10));
        let releases_xml = crate::http::agent(|config| config.timeout_global(wait))
            .get(RELEASES)
            .call()?
            .body_mut()
            .read_to_string()?;
        let doc = Document::parse(&releases_xml)?;
        let mut ret = vec![];
        for rel in doc.root_element().children() {
            if rel.has_tag_name("release")
                && rel.has_attribute("version")
                && rel.has_attribute("type")
            {
                let child = |name: &str| {
                    rel.children()
                        .filter(|n| n.has_tag_name(name))
                        .flat_map(|n| n.text())
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string()
                };
                ret.push(Release {
                    version: rel.attribute("version").unwrap().to_string(),
                    channel: rel.attribute("type").unwrap().to_string(),
                    url: child("url"),
                    msi: child("msi"),
                    sha256: child("sha256"),
                    notes: child("notes"),
                })
            }
        }
        Ok(ret)
    })
}

impl_context_error!(FetchReleasesError);
