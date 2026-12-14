import Testing

@testable import VaporCore

@Test
func theListOfALevelThatTheUserLeftIsOld() {
  var browser = CloudFolderBrowser()
  browser.reads("/Photos")
  browser.reads("/Trips")

  browser.take(.shown(CloudFolderListing(path: "/Photos", parent: "/", folders: [])), of: "/Photos")
  #expect(browser.level == .reading(path: "/Trips"))

  let trips = CloudFolderListing(path: "/Trips", parent: "/", folders: [])
  browser.take(.shown(trips), of: "/Trips")
  #expect(browser.level == .shown(trips))
}

@Test
func upOpensTheLevelThatHoldsThisOneAlsoAfterAFailure() {
  var browser = CloudFolderBrowser()
  browser.reads(nil)
  browser.take(.shown(CloudFolderListing(path: "/", parent: nil, folders: [])), of: nil)
  #expect(!browser.canGoUp, "the top")

  browser.reads("/Photos/2024")
  browser.take(.failed("the folder is gone"), of: "/Photos/2024")
  #expect(browser.canGoUp)
  #expect(browser.upPath == "/Photos")
  #expect(browser.path == "/Photos/2024")

  browser.reads("/Photos")
  browser.take(.noRoute("no route"), of: "/Photos")
  #expect(browser.upPath == nil, "the top")
  #expect(browser.canGoUp)
}

@Test
func theFirstLevelHoldsTheChosenFolder() {
  #expect(CloudFolderBrowser.parent(of: "/Vapor") == nil)
  #expect(CloudFolderBrowser.parent(of: "/Photos/2024") == "/Photos")
  #expect(CloudFolderBrowser.parent(of: "") == nil)
}
