
function parseAndInsertDoc(htmlString) {

  const parser = new DOMParser();
  const tempDoc = parser.parseFromString(htmlString, 'text/html');

  const allElements = tempDoc.querySelectorAll('*');

  allElements.forEach(element => {
    toAbsoluteElementAddresses(element);
    stripIntegrityAttributes(element);

    if (element.tagName === 'SCRIPT') {
      if (element.textContent && !element.src) {
          element.textContent = rewriteTextAddresses(element.textContent);
      }
    }

    if (element.tagName === 'STYLE') {
      if (element.textContent) {
          element.textContent = rewriteTextAddresses(element.textContent);
      }
    }
  });

  let modifiedHtml = tempDoc.documentElement.outerHTML;

  let charset = modifiedHtml.match(/content="text\/html;\s*charset=[^"]*"/);
  if(charset != null && charset.length !== 0){
    modifiedHtml = modifiedHtml.replace(charset[0], "content='text/html;charset=utf-8'");

  }

  document.open();
  document.write('<!DOCTYPE html>' + modifiedHtml);
  document.close();
}

function rewriteTextAddresses(content){
  let regex = new RegExp(`(https?:\\/\\/[^\s'"]+)`, 'g');

  content = content.replaceAll(regex, (match) => {
    if (match.startsWith("http://www.w3.org/") || match.startsWith("https://www.w3.org/")) return match;

    if (match.startsWith("http")) {
      return serviceOrigin + match;
    } else {
      return serviceAddressHost + "/" + match;
    }
  });

  return content;

}
