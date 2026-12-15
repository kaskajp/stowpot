# Stowpot Python SDK

[Stowpot CMS](https://stowpot.com/) · [SDK guide](https://stowpot.com/docs/sdks#python) · [REST API reference](https://stowpot.com/docs/rest-api)

Use Python 3.10 or later. Install the SDK from PyPI with `pip install stowpot`.

```python
import os
from stowpot import Stowpot

cms = Stowpot(base_url=os.environ["STOWPOT_URL"], token=os.environ["STOWPOT_TOKEN"])
page = cms.list_items(q="garage", limit=20)
print([item["title"] for item in page["items"]])
```

The initial SDK supports item and content type operations, pagination, item revisions, archive and restore, and idempotent item creation. Pass `next_cursor` as `cursor` on your next list call. API failures expose `status`, `code`, and `field` through `StowpotError`. Network failures propagate separately. The client accepts HTTPS and HTTP on loopback and blocks redirects.
