<?php
namespace App\Models;

class Store {
    public function put($x) { $this->log($x); }
    private function log($x) {}
}
