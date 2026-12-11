# Stowpot PHP SDK

Requires PHP 8.2 or later with cURL. After the Packagist release, install it with:

```sh
composer require stowpot/client
```

```php
require 'vendor/autoload.php';

$cms = new Stowpot\Client(getenv('STOWPOT_URL'), getenv('STOWPOT_TOKEN'));
$page = $cms->listItems(limit: 20, q: 'garage');
```

Use the returned `next_cursor` to continue a list. A Stowpot API failure throws `Stowpot\StowpotError` with `status`, `apiCode`, and `field`. For a checkout preview, add this directory as a local Composer path repository. Keep scoped credentials on the server.

The public Packagist release uses a subtree split of this directory so `composer.json` sits at the root of the tagged public package repository.
